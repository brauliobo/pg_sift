//! Unified PG host leaf wrapper for Format 1 subsystems (`sift_f1_pg_query` / `sift_f1_pg_op`)
//! and direct non-throwing PG/sift C imports, replacing ~140 per-hook C shims across the
//! demolished `core_f1_*_pg.c` files.

use core::ffi::{CStr, c_int, c_void};
use core::ptr;
use std::ffi::CString;

use sift_abi::ffi::CRelFileLocator;
use sift_abi::pg::{INVALID_BLOCK_NUMBER, INVALID_BUFFER};
use sift_abi::{SiftErrBuf, SiftStatus};

pub use STORE_ACCESS_SHARE_LOCK as PG_ACCESS_SHARE_LOCK;
pub use STORE_NOTICE_LEVEL as PG_ELEVEL_NOTICE;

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

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftF1PgArgs {
    pub p: [*mut c_void; 6],
    pub u: [u64; 6],
    pub i: [i64; 4],
    pub n: [u32; 4],
    pub b: [bool; 4],
}

impl SiftF1PgArgs {
    pub(crate) fn sub(code: u32) -> Self {
        let mut args = Self::default();
        args.n[0] = code;
        args
    }
    pub(crate) fn p(mut self, slot: usize, value: *mut c_void) -> Self {
        self.p[slot] = value;
        self
    }
    pub(crate) fn n(mut self, slot: usize, value: u32) -> Self {
        self.n[slot] = value;
        self
    }
    pub(crate) fn u(mut self, slot: usize, value: u64) -> Self {
        self.u[slot] = value;
        self
    }
    pub(crate) fn i(mut self, slot: usize, value: i64) -> Self {
        self.i[slot] = value;
        self
    }
    pub(crate) fn b(mut self, slot: usize, value: bool) -> Self {
        self.b[slot] = value;
        self
    }
}

impl Default for SiftF1PgArgs {
    fn default() -> Self {
        Self {
            p: [ptr::null_mut(); 6],
            u: [0; 6],
            i: [0; 4],
            n: [0; 4],
            b: [false; 4],
        }
    }
}

pub use sift_pg_table::types::CSiftF1Xlog as CSiftXlog;

pub use super::host_syms::*;

pub(crate) use crate::pg::externs::{
    ReadNextFullTransactionId, UnlockRelation, UnlockRelationOid, UnregisterSnapshot,
};

pub(crate) use sift_pg_base::pg::server::pg_verifymbstr;
#[cfg(feature = "testing")]
pub use sift_pg_base::pg::server::sift_page_edit_end;

unsafe extern "C" {
    pub(crate) fn sift_f1_pg_query(op: u32, a: *mut SiftF1PgArgs);
    pub(crate) fn sift_f1_pg_op(op: u32, a: *mut SiftF1PgArgs, err: *mut SiftErrBuf) -> SiftStatus;

    /* Direct non-throwing PostgreSQL server symbols */
    pub fn MarkBufferDirty(buffer: i32);

    /* Direct non-throwing sift C helpers in other shards */
    pub fn sift_page_edit_begin(e: *mut c_void, buf: i32, headlen: usize);
    pub(crate) fn sift_page_edit_extra(e: *mut c_void, off: usize, len: usize);
}

pub(crate) use sift_pg_core::sys::runtime::spool::{sift_spool_close, sift_spool_len};

pub(crate) use crate::host::sift_cache_limit_bytes;
pub(crate) use crate::host::sift_mem_maint_kb;

pub unsafe fn sift_srun_active(s: *const c_void) -> bool {
    let mut a = SiftF1PgArgs::sub(25).p(0, s.cast_mut());
    pg_query(7, &mut a);
    a.b[0]
}

pub unsafe fn sift_stat_add(id: u32, delta: i64) {
    let mut a = SiftF1PgArgs::sub(26).n(1, id).i(0, delta);
    pg_query(7, &mut a);
}

pub unsafe fn sift_tbl_seg_unfrozen(e: *const c_void) -> bool {
    let mut a = SiftF1PgArgs::sub(27).p(0, e.cast_mut());
    pg_query(7, &mut a);
    a.b[0]
}

pub fn relid_is_sift_table_op(relid: u32, err: *mut SiftErrBuf) -> Result<bool, SiftStatus> {
    let mut a = SiftF1PgArgs::sub(19).n(1, relid);
    let st = pg_op(19, &mut a, err);
    if st.is_ok() { Ok(a.b[0]) } else { Err(st) }
}

#[inline]
pub fn pg_query(op: u32, a: &mut SiftF1PgArgs) {
    // SAFETY: `sift_f1_pg_query` only executes non-throwing PG accessors.
    unsafe { sift_f1_pg_query(op, a) };
}

#[inline]
pub fn pg_op(op: u32, a: &mut SiftF1PgArgs, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: `sift_f1_pg_op` wraps all throwing PG calls inside `SIFT_HOST_TRY`.
    unsafe { sift_f1_pg_op(op, a, err) }
}

pub fn check_interrupts(err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = SiftF1PgArgs::default();
    pg_op(1, &mut a, err)
}

pub fn rel_nblocks(rel: *mut c_void, n_out: &mut u32, err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = SiftF1PgArgs::default().p(0, rel);
    let st = pg_op(2, &mut a, err);
    if st.is_ok() {
        *n_out = a.n[0];
    }
    st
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

pub fn rel_info(rel: *mut c_void) -> StoreRelationInfo {
    let mut a = SiftF1PgArgs::default().p(0, rel);
    pg_query(1, &mut a);
    StoreRelationInfo {
        oid: a.n[0],
        rel_file: a.n[1],
        spc_oid: a.n[2],
        db_oid: a.n[3],
        is_index: a.b[0],
        file_is_new: a.b[1],
        is_partitioned_index: a.b[2],
        is_bm25_am: a.b[3],
        indrelid: a.i[0] as u32,
        is_temp: (a.i[1] & 1) != 0,
        indisready_false: (a.i[1] & 2) != 0,
    }
}

pub fn rel_name_string(rel: *mut c_void) -> String {
    let mut buf = [0u8; 128];
    let mut a = SiftF1PgArgs::default()
        .p(0, rel)
        .p(1, buf.as_mut_ptr().cast())
        .u(0, buf.len() as u64);
    pg_query(1, &mut a);
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..end]).into_owned()
}

pub fn rel_name_into(rel: *mut c_void, buf: *mut u8, cap: usize) {
    let mut a = SiftF1PgArgs::default()
        .p(0, rel)
        .p(1, buf.cast())
        .u(0, cap as u64);
    pg_query(1, &mut a);
}

pub fn rel_locator(rel: *mut c_void) -> CRelFileLocator {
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
    let mut a = SiftF1PgArgs::default().i(0, i64::from(buf));
    pg_query(2, &mut a);
    BufPageInfo {
        page: a.p[0].cast(),
        blk: a.n[0],
        used: a.n[1],
        layout_ok: a.b[0],
        is_new: a.b[1],
    }
}

/// Reads and optionally locks a buffer:
/// `read_kind`: 0=ReadBuffer, 1=RBM_NORMAL(ring), 2=RBM_ZERO_AND_LOCK(ring), 3=RBM_NORMAL(NULL), 4=ReleaseAndReadBuffer(`old_buf`).
/// `lock_mode`: 0=none, 1=SHARE, 2=EXCL, 3=ConditionalLockBuffer (`cond_ok`).
#[allow(clippy::too_many_arguments)]
pub fn read_buf_op(
    rel: *mut c_void,
    blk: u32,
    read_kind: i64,
    old_buf: i32,
    lock_mode: u32,
    buf_out: &mut i32,
    page_out: &mut *mut u8,
    cond_ok: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF1PgArgs::default()
        .p(0, rel)
        .n(0, blk)
        .i(0, read_kind)
        .i(1, i64::from(old_buf))
        .n(1, lock_mode);
    let st = pg_op(3, &mut a, err);
    if st.is_ok() {
        *buf_out = a.i[0] as i32;
        *page_out = a.p[1].cast();
        *cond_ok = a.b[0];
    }
    st
}

pub fn lock_buf_op(
    buf: i32,
    lock_mode: u32,
    cond_ok: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut b = buf;
    let mut pg = ptr::null_mut();
    read_buf_op(
        ptr::null_mut(),
        INVALID_BLOCK_NUMBER,
        0,
        buf,
        lock_mode,
        &mut b,
        &mut pg,
        cond_ok,
        err,
    )
}

pub fn page_init_img(page: *mut u8, ptype: u16, generation: u64) {
    let mut a = SiftF1PgArgs::default()
        .p(0, page.cast())
        .n(0, u32::from(ptype))
        .u(0, generation)
        .b(0, true);
    pg_query(4, &mut a);
}

pub fn page_set_used(page: *mut u8, used: u32) {
    let mut a = SiftF1PgArgs::default()
        .p(0, page.cast())
        .n(0, used)
        .b(0, false);
    pg_query(4, &mut a);
}

pub fn xlog_start(rel: *mut c_void, xs: &mut CSiftXlog, err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = SiftF1PgArgs::default()
        .p(0, rel)
        .p(1, ptr::from_mut(xs).cast())
        .n(0, 0);
    pg_op(4, &mut a, err)
}

pub fn xlog_register(
    xs: &mut CSiftXlog,
    buf: i32,
    flags: i64,
    page_out: &mut *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF1PgArgs::default()
        .p(1, ptr::from_mut(xs).cast())
        .i(0, i64::from(buf))
        .i(1, flags)
        .n(0, 1);
    let st = pg_op(4, &mut a, err);
    if st.is_ok() {
        *page_out = a.p[2].cast();
    }
    st
}

pub fn xlog_finish(xs: &mut CSiftXlog, err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = SiftF1PgArgs::default()
        .p(1, ptr::from_mut(xs).cast())
        .n(0, 2);
    pg_op(4, &mut a, err)
}

pub fn xlog_abort(xs: &mut CSiftXlog, err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = SiftF1PgArgs::default()
        .p(1, ptr::from_mut(xs).cast())
        .n(0, 3);
    pg_op(4, &mut a, err)
}

pub fn log_pages(
    rel: *mut c_void,
    bufs: *const i32,
    pages: *const *mut u8,
    n: i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF1PgArgs::default()
        .p(0, rel)
        .p(1, bufs.cast_mut().cast())
        .p(2, pages.cast_mut().cast())
        .i(0, i64::from(n))
        .n(0, 4);
    pg_op(4, &mut a, err)
}

pub fn lock_page(rel: *mut c_void, blk: u32, excl: bool, err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = SiftF1PgArgs::default()
        .p(0, rel)
        .n(0, 0)
        .n(1, blk)
        .b(0, excl);
    pg_op(5, &mut a, err)
}

pub fn cond_lock_page(
    rel: *mut c_void,
    blk: u32,
    excl: bool,
    got: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF1PgArgs::default()
        .p(0, rel)
        .n(0, 1)
        .n(1, blk)
        .b(0, excl);
    let st = pg_op(5, &mut a, err);
    if st.is_ok() {
        *got = a.b[1];
    }
    st
}

pub fn unlock_page(rel: *mut c_void, blk: u32, excl: bool) {
    // SAFETY: `UnlockPage` is non-throwing for a held page lock.
    unsafe { UnlockPage(rel, blk, if excl { 7 } else { 5 }) };
}

pub fn current_mcxt() -> *mut c_void {
    let mut a = SiftF1PgArgs::sub(3);
    pg_query(7, &mut a);
    a.p[0]
}

pub fn switch_mcxt(cx: *mut c_void) -> *mut c_void {
    let mut a = SiftF1PgArgs::sub(4).p(1, cx);
    pg_query(7, &mut a);
    a.p[0]
}

pub fn visit_phase(which: u32) {
    let mut a = SiftF1PgArgs::sub(8).n(1, which);
    pg_query(7, &mut a);
}

#[inline]
pub fn read_next_xid() -> u32 {
    // SAFETY: `ReadNextFullTransactionId` is a non-throwing PG symbol.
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
    rel: *mut c_void,
    msg: &str,
    detail: Option<&str>,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    raise_damage_op(0, rel, msg, detail, None, err)
}

fn raise_damage_op(
    n0: u32,
    rel: *mut c_void,
    msg: &str,
    detail: Option<&str>,
    hint: Option<&str>,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let cm = cstr_tmp(msg);
    let cd = detail.map(cstr_tmp);
    let ch = hint.map(cstr_tmp);
    let mut a = SiftF1PgArgs::default()
        .p(0, rel)
        .p(1, cm.as_ptr().cast_mut().cast());
    for (slot, text) in a.p[2..4].iter_mut().zip([&cd, &ch]) {
        *slot = text
            .as_ref()
            .map_or(ptr::null_mut(), |c| c.as_ptr().cast_mut().cast());
    }
    a.n[0] = n0;
    pg_op(13, &mut a, err)
}

pub fn raise_damage_index(
    rel: *mut c_void,
    msg: &str,
    detail: Option<&str>,
    hint: Option<&str>,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    raise_damage_op(1, rel, msg, detail, hint, err)
}

pub fn raise_seg_corrupt(
    rel: *mut c_void,
    generation: u64,
    msg: &str,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let cm = cstr_tmp(msg);
    let mut a = SiftF1PgArgs::default()
        .p(0, rel)
        .p(1, cm.as_ptr().cast_mut().cast())
        .u(0, generation)
        .n(0, 2);
    pg_op(13, &mut a, err)
}

pub fn raise_store_corrupt(rel: *mut c_void, msg: &str, err: *mut SiftErrBuf) -> SiftStatus {
    let cm = cstr_tmp(msg);
    let mut a = SiftF1PgArgs::default()
        .p(0, rel)
        .p(1, cm.as_ptr().cast_mut().cast())
        .n(0, 3);
    pg_op(13, &mut a, err)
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
    let mut a = SiftF1PgArgs::default()
        .p(1, cm.as_ptr().cast_mut().cast())
        .p(2, optional_cstr(cd.as_deref()))
        .p(3, optional_cstr(ch.as_deref()))
        .i(0, elevel)
        .n(0, 4)
        .n(1, sqlstate);
    pg_op(13, &mut a, err)
}

pub fn quote_ident_str(
    rel: *mut c_void,
    qualified: bool,
    err: *mut SiftErrBuf,
) -> Result<String, SiftStatus> {
    let mut a = SiftF1PgArgs::default().p(0, rel);
    a.n[0] = if qualified { 6 } else { 5 };
    let st = pg_op(13, &mut a, err);
    if !st.is_ok() {
        return Err(st);
    }
    if a.p[1].is_null() {
        return Ok(String::new());
    }
    // SAFETY: PG `quote_*` returns a valid NUL-terminated palloc'd C string.
    let s = unsafe { CStr::from_ptr(a.p[1].cast()) }
        .to_string_lossy()
        .into_owned();
    Ok(s)
}

/// Checks a page via `core_store::sift_rs_f1_store_check_page` directly in Rust.
pub fn check_page_rs(
    rel: *mut c_void,
    buf: i32,
    ptype: impl Into<u32>,
    generation: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards to `sift_rs_f1_store_check_page` with valid PG relation and buffer.
    unsafe {
        crate::store::store::sift_rs_f1_store_check_page(
            rel,
            buf,
            ptype.into() as u16,
            generation,
            err,
        )
    }
}

/* ---- Direct C-ABI compatibility helpers for `r3_f1_ct_ffi` submodules ---- */

#[inline]
pub(crate) fn sift_f1c_recovery_in_progress() -> bool {
    // SAFETY: `RecoveryInProgress` is non-throwing.
    unsafe { RecoveryInProgress() }
}

#[inline]
pub(crate) fn sift_f1c_unlock_release_buf(buf: i32) {
    // SAFETY: caller owns a locked, pinned buffer.
    unsafe { UnlockReleaseBuffer(buf) };
}

#[inline]
pub(crate) fn with_buffer_unlocked<T>(buf: i32, inspect: impl FnOnce() -> T) -> T {
    unsafe { LockBuffer(buf, PG_BUF_UNLOCK as c_int) };
    let result = inspect();
    unsafe { LockBuffer(buf, PG_BUF_SHARE as c_int) };
    result
}

pub(crate) unsafe fn sift_f1c_buf_copy_page(buf: i32, dst: *mut u8) {
    let info = buf_page_info(buf);
    if !info.page.is_null() && !dst.is_null() {
        // SAFETY: `info.page` and `dst` are valid BLCKSZ page buffers.
        unsafe { ptr::copy_nonoverlapping(info.page, dst, crate::consts::SIFT_BLCKSZ) };
    }
}

pub(crate) unsafe fn sift_f1c_buf_page_info(
    buf: i32,
    blk_out: *mut u32,
    page_out: *mut u8,
    layout_ok_out: *mut bool,
) {
    let info = buf_page_info(buf);
    // SAFETY: caller provides valid output pointers and a BLCKSZ page buffer.
    unsafe {
        if let Some(p) = blk_out.as_mut() {
            *p = info.blk;
        }
        if !info.page.is_null() && !page_out.is_null() {
            ptr::copy_nonoverlapping(info.page, page_out, crate::consts::SIFT_BLCKSZ);
        }
        if let Some(p) = layout_ok_out.as_mut() {
            *p = info.layout_ok;
        }
    }
}

pub(crate) fn sift_f1c_dirchain_cache_register() {
    let mut a = SiftF1PgArgs::sub(0);
    pg_query(5, &mut a);
}

pub(crate) fn sift_f1c_dir_memo_cache_register() {
    let mut a = SiftF1PgArgs::sub(1);
    pg_query(5, &mut a);
}

pub(crate) fn sift_f1c_limit_max_segments(def: i64) -> i64 {
    let mut a = SiftF1PgArgs::default().i(0, def);
    pg_query(3, &mut a);
    a.i[0]
}

pub(crate) fn open_idx_op(
    relid: u32,
    must_exist: bool,
    lock: i64,
    err: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    let mut oa = SiftF1PgArgs::sub(12)
        .n(2, relid)
        .b(0, must_exist)
        .i(0, lock);
    let st = pg_op(18, &mut oa, err);
    if st.is_ok() { Ok(oa.p[1]) } else { Err(st) }
}

pub(crate) fn close_idx_op(idx: *mut c_void, lock: i64, err: *mut SiftErrBuf) {
    let mut ca = SiftF1PgArgs::sub(13).p(0, idx).i(0, lock);
    let _ = pg_op(18, &mut ca, err);
}

pub(crate) fn col_rel_key_info(index: *mut c_void) -> (*mut c_void, c_int) {
    let mut r = ptr::null_mut();
    // SAFETY: calls PG leaf op 18/19 inside `pg_rs_call`.
    unsafe {
        sift_pg_base::pg::frame::pg_rs_call(index, |eb| {
            let mut a = SiftF1PgArgs::sub(19).p(0, index);
            let st = pg_op(18, &mut a, eb);
            if st.is_ok() {
                r = a.p[1];
            }
            st
        });
    }
    let mut ca = SiftF1PgArgs::sub(18).p(0, r);
    pg_query(7, &mut ca);
    (ca.p[1], ca.i[0] as c_int)
}

pub(crate) fn cseg_open_op(
    rel: *mut c_void,
    entry: *const c_void,
    mcxt: *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    let mut oa = SiftF1PgArgs::sub(4)
        .p(0, rel)
        .p(1, entry.cast_mut())
        .p(3, mcxt);
    let st = pg_op(18, &mut oa, err);
    if st.is_ok() { Ok(oa.p[2]) } else { Err(st) }
}

pub(crate) fn edit_page_bytes_op(
    rel: *mut c_void,
    buf: i32,
    off: usize,
    src: *const u8,
    len: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF1PgArgs::default()
        .p(0, rel)
        .p(1, src.cast_mut().cast())
        .i(0, i64::from(buf))
        .u(0, off as u64)
        .u(1, len as u64)
        .n(0, 9);
    pg_op(4, &mut a, err)
}

pub(crate) fn read_checked_meta_or_dir(
    index: *mut c_void,
    blk: u32,
    ptype: u32,
    mode: i32,
    buf_out: &mut i32,
    page_out: &mut *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut b = INVALID_BUFFER;
    let mut p = ptr::null_mut();
    let mut cond = false;
    crate::try_status!(read_buf_op(
        index,
        blk,
        1,
        INVALID_BUFFER,
        mode as u32,
        &mut b,
        &mut p,
        &mut cond,
        err,
    ));
    let st = check_page_rs(index, b, ptype, 0, err);
    if !st.is_ok() {
        // SAFETY: `b` is locked and pinned.
        unsafe { UnlockReleaseBuffer(b) };
        return st;
    }
    *buf_out = b;
    *page_out = p;
    SiftStatus::Ok
}

pub(crate) fn read_checked_buf(
    rel: *mut c_void,
    blk: u32,
    mode: u32,
    ptype: u32,
    generation: u64,
    err: *mut SiftErrBuf,
) -> Result<(i32, *mut u8), SiftStatus> {
    let (b, p) = read_buf_mode(rel, blk, 0, mode, err)?;
    let st = check_page_rs(rel, b, ptype, generation, err);
    if !st.is_ok() {
        // SAFETY: `b` is locked and pinned.
        unsafe { UnlockReleaseBuffer(b) };
        return Err(st);
    }
    Ok((b, p))
}

pub(crate) fn xlog_edit_one<F>(
    rel: *mut c_void,
    buf: i32,
    flags: i64,
    err: *mut SiftErrBuf,
    f: F,
) -> SiftStatus
where
    F: FnOnce(*mut u8),
{
    let mut xs = CSiftXlog::default();
    let mut wp = ptr::null_mut();
    let mut st = xlog_start(rel, &mut xs, err);
    if st.is_ok() {
        st = xlog_register(&mut xs, buf, flags, &mut wp, err);
    }
    if st.is_ok() {
        f(wp);
        st = xlog_finish(&mut xs, err);
    }
    st
}

pub(crate) fn check_page_loop_bound(
    rel: *mut c_void,
    vis: u32,
    buf: i32,
    msg: &str,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if vis > 4096 {
        let mut nblks = 0u32;
        let st = rel_nblocks(rel, &mut nblks, err);
        if !st.is_ok() {
            unsafe { UnlockReleaseBuffer(buf) };
            return st;
        }
        if vis > nblks {
            unsafe { UnlockReleaseBuffer(buf) };
            return raise_store_corrupt(rel, msg, err);
        }
    }
    SiftStatus::Ok
}

pub(crate) fn tbl_refresh_dir_op(
    rel: *mut c_void,
    st_rel: *mut c_void,
    full: bool,
    err: *mut SiftErrBuf,
) -> Result<*const c_void, SiftStatus> {
    let mut ra = SiftF1PgArgs::default();
    ra.n[0] = if full { 8 } else { 7 };
    ra.p[0] = rel;
    ra.p[1] = st_rel;
    let st = pg_op(18, &mut ra, err);
    if !st.is_ok() {
        return Err(st);
    }
    let mut da = SiftF1PgArgs::sub(19).p(0, st_rel);
    pg_query(7, &mut da);
    Ok(da.p[1])
}

pub fn read_buf_mode(
    rel: *mut c_void,
    blk: u32,
    strategy: i64,
    lock: u32,
    err: *mut SiftErrBuf,
) -> Result<(i32, *mut u8), SiftStatus> {
    let mut b = INVALID_BUFFER;
    let mut p = ptr::null_mut();
    let mut cond = false;
    let st = read_buf_op(
        rel,
        blk,
        strategy,
        INVALID_BUFFER,
        lock,
        &mut b,
        &mut p,
        &mut cond,
        err,
    );
    if st.is_ok() { Ok((b, p)) } else { Err(st) }
}

pub fn wt_open_op(
    rel: *mut c_void,
    mode: u32,
    err: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    let mut wa = SiftF1PgArgs::sub(11).n(1, mode).p(0, rel);
    let st = pg_op(5, &mut wa, err);
    if st.is_ok() { Ok(wa.p[1]) } else { Err(st) }
}

pub fn wt_finish_op(wt: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    let mut fa = SiftF1PgArgs::sub(9).p(0, wt);
    pg_op(5, &mut fa, err)
}

pub(crate) fn xlog_edit_two<F>(
    rel: *mut c_void,
    b0: i32,
    b1: i32,
    err: *mut SiftErrBuf,
    f: F,
) -> SiftStatus
where
    F: FnOnce(*mut u8, *mut u8),
{
    let mut xs = CSiftXlog::default();
    let mut p0 = ptr::null_mut();
    let mut p1 = ptr::null_mut();
    let mut st = xlog_start(rel, &mut xs, err);
    if st.is_ok() {
        st = xlog_register(&mut xs, b0, 0, &mut p0, err);
    }
    if st.is_ok() && b1 != INVALID_BUFFER {
        st = xlog_register(&mut xs, b1, 0, &mut p1, err);
    }
    if st.is_ok() {
        f(p0, p1);
        st = xlog_finish(&mut xs, err);
    }
    st
}

#[cfg(feature = "testing")]
pub(crate) fn dir_test_op(n0: u32, b0: bool, err: *mut SiftErrBuf) -> SiftStatus {
    let mut da = SiftF1PgArgs::sub(n0).b(0, b0);
    pg_op(16, &mut da, err)
}
