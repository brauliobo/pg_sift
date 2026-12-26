//! Unified PG host leaf wrapper for Format 1 subsystems (`sift_f1_pg_query` / `sift_f1_pg_op`)
//! and direct non-throwing PG/sift C imports, replacing ~140 per-hook C shims across the
//! demolished `core_f1_*_pg.c` files.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use std::ffi::CString;

use sift_abi::ffi::CRelFileLocator;
use sift_abi::pg::{INVALID_BLOCK_NUMBER, INVALID_BUFFER};
use sift_abi::{SiftErrBuf, SiftStatus};

pub(crate) const PG_NO_LOCK: i64 = 0;
pub(crate) const PG_ACCESS_SHARE_LOCK: i64 = 1;
pub(crate) const PG_ROW_EXCLUSIVE_LOCK: i64 = 3;
pub(crate) const PG_SHARE_UPDATE_EXCLUSIVE_LOCK: i64 = 4;
pub(crate) const PG_EXCLUSIVE_LOCK: i64 = 7;
pub(crate) const PG_ACCESS_EXCLUSIVE_LOCK: i64 = 8;

pub(crate) const PG_BUF_UNLOCK: u32 = 0;
pub(crate) const PG_BUF_SHARE: u32 = 1;
pub(crate) const PG_BUF_EXCL: u32 = 2;
pub(crate) const PG_BUF_COND: u32 = 3;

pub(crate) const PG_ELEVEL_DEBUG1: i64 = 14;
pub(crate) const PG_ELEVEL_DEBUG2: i64 = 13;
pub(crate) const PG_ELEVEL_LOG: i64 = 15;
pub(crate) const PG_ELEVEL_NOTICE: i64 = 18;
pub(crate) const PG_ELEVEL_WARNING: i64 = 19;
pub(crate) const PG_ELEVEL_ERROR: i64 = 21;

pub(crate) const PG_ERRCODE_PROGRAM_LIMIT_EXCEEDED: u32 = make_sqlstate(*b"54000");
pub(crate) const PG_ERRCODE_FEATURE_NOT_SUPPORTED: u32 = make_sqlstate(*b"0A000");
pub(crate) const PG_ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE: u32 = make_sqlstate(*b"55000");
pub(crate) const PG_ERRCODE_OPERATOR_INTERVENTION: u32 = make_sqlstate(*b"57000");

pub(crate) const fn make_sqlstate(c: [u8; 5]) -> u32 {
    (((c[0].wrapping_sub(b'0')) & 0x3F) as u32)
        | ((((c[1].wrapping_sub(b'0')) & 0x3F) as u32) << 6)
        | ((((c[2].wrapping_sub(b'0')) & 0x3F) as u32) << 12)
        | ((((c[3].wrapping_sub(b'0')) & 0x3F) as u32) << 18)
        | ((((c[4].wrapping_sub(b'0')) & 0x3F) as u32) << 24)
}

pub(crate) const SIFT_METAPAGE_BLKNO: u32 = 0;
pub(crate) const SIFT_DIRECTORY_BLKNO: u32 = 1;
pub(crate) const SIFT_ACTIVE_LOCK_BLKNO: u32 = 2;
pub(crate) const SIFT_LOAD_LOCK_BLKNO: u32 = 5;
pub(crate) const SIFT_TOMB_LOCK_BLKNO: u32 = 4;
pub(crate) const FIRST_DATA_BLKNO: u32 = 2;
pub(crate) const MAX_GENERIC_XLOG_PAGES: usize = 4;
pub(crate) const GENERIC_XLOG_FULL_IMAGE: i64 = 0x0001;

pub(crate) const SIFT_PT_META: u32 = 1;
pub(crate) const SIFT_PT_DIRECTORY: u32 = 2;
pub(crate) const SIFT_PT_SEGHEADER: u32 = 3;
pub(crate) const SIFT_PT_DATA: u32 = 4;
pub(crate) const SIFT_PT_LIVE: u32 = 5;
pub(crate) const SIFT_PT_WBUFHEADER: u32 = 6;
pub(crate) const SIFT_PT_WBUFDATA: u32 = 7;
pub(crate) const SIFT_PT_FREELIST: u32 = 8;

pub(crate) const SIFT_WBUFPAGE_SEALED: u16 = 0x0001;
pub(crate) const SIFT_WBUFPAGE_PJDIR: u16 = 0x0040;
pub(crate) const SIFT_WBUF_SUMMARY_MAGIC: u32 = 0x5357_4253;
pub(crate) const SIFT_WBUF_SUMMARY_OFF: usize = 104;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(crate) struct SiftF1PgArgs {
    pub p: [*mut c_void; 6],
    pub u: [u64; 6],
    pub i: [i64; 4],
    pub n: [u32; 4],
    pub b: [bool; 4],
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

/// C-ABI `SiftXlog` (80 bytes, `src/core/xlog.h`).
#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CSiftXlog {
    pub index: *mut c_void,
    pub state: *mut c_void,
    pub n: c_int,
    pub buf: [i32; MAX_GENERIC_XLOG_PAGES],
    pub _pad: u32,
    pub page: [*mut u8; MAX_GENERIC_XLOG_PAGES],
    pub full: [bool; MAX_GENERIC_XLOG_PAGES],
    pub _pad2: [u8; 4],
}

const _: () = assert!(core::mem::size_of::<CSiftXlog>() == 80);

impl Default for CSiftXlog {
    fn default() -> Self {
        Self {
            index: ptr::null_mut(),
            state: ptr::null_mut(),
            n: 0,
            buf: [INVALID_BUFFER; MAX_GENERIC_XLOG_PAGES],
            _pad: 0,
            page: [ptr::null_mut(); MAX_GENERIC_XLOG_PAGES],
            full: [false; MAX_GENERIC_XLOG_PAGES],
            _pad2: [0; 4],
        }
    }
}

pub(crate) use crate::pg::externs::sift_pg_lock_buffer as LockBuffer;

unsafe extern "C" {
    pub(crate) fn sift_f1_pg_query(op: u32, a: *mut SiftF1PgArgs);
    pub(crate) fn sift_f1_pg_op(op: u32, a: *mut SiftF1PgArgs, err: *mut SiftErrBuf) -> SiftStatus;

    /* Direct non-throwing PostgreSQL server symbols */
    pub(crate) fn UnlockReleaseBuffer(buffer: i32);
    pub(crate) fn ReleaseBuffer(buffer: i32);
    pub(crate) fn MarkBufferDirty(buffer: i32);
    pub(crate) fn UnlockPage(relation: *mut c_void, blkno: u32, lockmode: c_int);
    pub(crate) fn UnlockRelation(relation: *mut c_void, lockmode: c_int);
    pub(crate) fn UnlockRelationOid(relid: u32, lockmode: c_int);
    pub(crate) fn RecoveryInProgress() -> bool;
    pub(crate) fn GetCurrentTimestamp() -> i64;
    pub(crate) fn GetCurrentCommandId(used: bool) -> u32;
    pub(crate) fn ReadNextFullTransactionId() -> u64;
    pub(crate) fn GetTopTransactionIdIfAny() -> u32;
    pub(crate) fn GetTopFullTransactionIdIfAny() -> u64;
    pub(crate) fn TransactionIdIsCurrentTransactionId(xid: u32) -> bool;
    pub(crate) fn XidInMVCCSnapshot(xid: u32, snapshot: *const c_void) -> bool;
    pub(crate) fn CheckRelationLockedByMe(
        relation: *mut c_void,
        lockmode: c_int,
        orstronger: bool,
    ) -> bool;
    pub(crate) fn pg_verifymbstr(mbstr: *const c_char, len: c_int, noError: bool) -> bool;
    pub(crate) fn hash_destroy(hashp: *mut c_void);
    pub(crate) fn bms_free(a: *mut c_void);
    pub(crate) fn IsInParallelMode() -> bool;
    pub(crate) fn MemoryContextDelete(context: *mut c_void);
    pub(crate) fn MemoryContextReset(context: *mut c_void);
    pub(crate) fn UnregisterSnapshot(snapshot: *mut c_void);
    pub(crate) fn BufferGetBlockNumber(buffer: i32) -> u32;

    /* Direct non-throwing sift C helpers in other shards */
    pub(crate) fn sift_maint_standby_info(lsn: *mut u64, count: *mut c_int) -> bool;
    pub(crate) fn sift_maintenance_busy(rel: *mut c_void) -> bool;
    pub(crate) fn sift_cseg_close(seg: *mut c_void);
    pub(crate) fn sift_cseg_live_rows(seg: *const c_void) -> u64;
    pub(crate) fn sift_cseg_preagg_bytes(seg: *const c_void) -> u64;
    pub(crate) fn sift_cseg_ver_range(seg: *const c_void, lo: *mut u32, hi: *mut u32);
    pub(crate) fn sift_cseg_net_has(seg: *const c_void, u: u32, ndead: u32) -> bool;
    pub(crate) fn sift_cseg_net_due(seg: *const c_void) -> bool;
    pub(crate) fn sift_maint_unlock(rel: *mut c_void);
    pub(crate) fn sift_horizon_removable(rel: *mut c_void, xid: u64) -> bool;
    pub(crate) fn sift_wt_abort(wt: *mut c_void);
    pub(crate) fn sift_page_edit_begin(e: *mut c_void, buf: i32, headlen: usize);
    pub(crate) fn sift_page_edit_extra(e: *mut c_void, off: usize, len: usize);
    pub(crate) fn sift_page_edit_end(index: *mut c_void, e: *mut c_void, n: c_int);
}

pub(crate) use crate::core_runtime::spool_ffi::{sift_spool_close, sift_spool_len};

pub(crate) use crate::r3_core_ffi::cachebudget_evict::sift_cache_limit_bytes;
pub(crate) use crate::r3_core_ffi::memtrack::sift_mem_maint_kb;

pub(crate) unsafe fn sift_srun_active(s: *const c_void) -> bool {
    let mut a = SiftF1PgArgs::default();
    a.n[0] = 25;
    a.p[0] = s.cast_mut();
    pg_query(7, &mut a);
    a.b[0]
}

pub(crate) unsafe fn sift_stat_add(id: u32, delta: i64) {
    let mut a = SiftF1PgArgs::default();
    a.n[0] = 26;
    a.n[1] = id;
    a.i[0] = delta;
    pg_query(7, &mut a);
}

pub(crate) unsafe fn sift_tbl_seg_unfrozen(e: *const c_void) -> bool {
    let mut a = SiftF1PgArgs::default();
    a.n[0] = 27;
    a.p[0] = e.cast_mut();
    pg_query(7, &mut a);
    a.b[0]
}

pub(crate) fn relid_is_sift_table_op(relid: u32, err: *mut SiftErrBuf) -> Result<bool, SiftStatus> {
    let mut a = SiftF1PgArgs::default();
    a.n[0] = 19;
    a.n[1] = relid;
    let st = pg_op(19, &mut a, err);
    if st.is_ok() { Ok(a.b[0]) } else { Err(st) }
}

#[inline]
pub(crate) fn pg_query(op: u32, a: &mut SiftF1PgArgs) {
    // SAFETY: `sift_f1_pg_query` only executes non-throwing PG accessors.
    unsafe { sift_f1_pg_query(op, a) };
}

#[inline]
pub(crate) fn pg_op(op: u32, a: &mut SiftF1PgArgs, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: `sift_f1_pg_op` wraps all throwing PG calls inside `SIFT_HOST_TRY`.
    unsafe { sift_f1_pg_op(op, a, err) }
}

pub(crate) fn check_interrupts(err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = SiftF1PgArgs::default();
    pg_op(1, &mut a, err)
}

pub(crate) fn rel_nblocks(rel: *mut c_void, n_out: &mut u32, err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = SiftF1PgArgs::default();
    a.p[0] = rel;
    let st = pg_op(2, &mut a, err);
    if st.is_ok() {
        *n_out = a.n[0];
    }
    st
}

#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct RelInfo {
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

pub(crate) fn rel_info(rel: *mut c_void) -> RelInfo {
    let mut a = SiftF1PgArgs::default();
    a.p[0] = rel;
    pg_query(1, &mut a);
    RelInfo {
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

pub(crate) fn rel_name_string(rel: *mut c_void) -> String {
    let mut buf = [0u8; 128];
    let mut a = SiftF1PgArgs::default();
    a.p[0] = rel;
    a.p[1] = buf.as_mut_ptr().cast();
    a.u[0] = buf.len() as u64;
    pg_query(1, &mut a);
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..end]).into_owned()
}

pub(crate) fn rel_name_into(rel: *mut c_void, buf: *mut u8, cap: usize) {
    let mut a = SiftF1PgArgs::default();
    a.p[0] = rel;
    a.p[1] = buf.cast();
    a.u[0] = cap as u64;
    pg_query(1, &mut a);
}

pub(crate) fn rel_locator(rel: *mut c_void) -> CRelFileLocator {
    let r = rel_info(rel);
    CRelFileLocator {
        spc_oid: r.spc_oid,
        db_oid: r.db_oid,
        rel_number: r.rel_file,
    }
}

#[derive(Copy, Clone, Debug)]
pub(crate) struct BufPageInfo {
    pub page: *mut u8,
    pub blk: u32,
    pub used: u32,
    pub layout_ok: bool,
    pub is_new: bool,
}

pub(crate) fn buf_page_info(buf: i32) -> BufPageInfo {
    let mut a = SiftF1PgArgs::default();
    a.i[0] = i64::from(buf);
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
pub(crate) fn read_buf_op(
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
    let mut a = SiftF1PgArgs::default();
    a.p[0] = rel;
    a.n[0] = blk;
    a.i[0] = read_kind;
    a.i[1] = i64::from(old_buf);
    a.n[1] = lock_mode;
    let st = pg_op(3, &mut a, err);
    if st.is_ok() {
        *buf_out = a.i[0] as i32;
        *page_out = a.p[1].cast();
        *cond_ok = a.b[0];
    }
    st
}

pub(crate) fn lock_buf_op(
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

pub(crate) fn page_init_img(page: *mut u8, ptype: u16, generation: u64) {
    let mut a = SiftF1PgArgs::default();
    a.p[0] = page.cast();
    a.n[0] = u32::from(ptype);
    a.u[0] = generation;
    a.b[0] = true;
    pg_query(4, &mut a);
}

pub(crate) fn page_set_used(page: *mut u8, used: u32) {
    let mut a = SiftF1PgArgs::default();
    a.p[0] = page.cast();
    a.n[0] = used;
    a.b[0] = false;
    pg_query(4, &mut a);
}

pub(crate) fn xlog_start(rel: *mut c_void, xs: &mut CSiftXlog, err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = SiftF1PgArgs::default();
    a.p[0] = rel;
    a.p[1] = ptr::from_mut(xs).cast();
    a.n[0] = 0;
    pg_op(4, &mut a, err)
}

pub(crate) fn xlog_register(
    xs: &mut CSiftXlog,
    buf: i32,
    flags: i64,
    page_out: &mut *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF1PgArgs::default();
    a.p[1] = ptr::from_mut(xs).cast();
    a.i[0] = i64::from(buf);
    a.i[1] = flags;
    a.n[0] = 1;
    let st = pg_op(4, &mut a, err);
    if st.is_ok() {
        *page_out = a.p[2].cast();
    }
    st
}

pub(crate) fn xlog_finish(xs: &mut CSiftXlog, err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = SiftF1PgArgs::default();
    a.p[1] = ptr::from_mut(xs).cast();
    a.n[0] = 2;
    pg_op(4, &mut a, err)
}

pub(crate) fn xlog_abort(xs: &mut CSiftXlog, err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = SiftF1PgArgs::default();
    a.p[1] = ptr::from_mut(xs).cast();
    a.n[0] = 3;
    pg_op(4, &mut a, err)
}

pub(crate) fn log_pages(
    rel: *mut c_void,
    bufs: *const i32,
    pages: *const *mut u8,
    n: i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF1PgArgs::default();
    a.p[0] = rel;
    a.p[1] = bufs.cast_mut().cast();
    a.p[2] = pages.cast_mut().cast();
    a.i[0] = i64::from(n);
    a.n[0] = 4;
    pg_op(4, &mut a, err)
}

pub(crate) fn lock_page(
    rel: *mut c_void,
    blk: u32,
    excl: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF1PgArgs::default();
    a.p[0] = rel;
    a.n[0] = 0;
    a.n[1] = blk;
    a.b[0] = excl;
    pg_op(5, &mut a, err)
}

pub(crate) fn cond_lock_page(
    rel: *mut c_void,
    blk: u32,
    excl: bool,
    got: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF1PgArgs::default();
    a.p[0] = rel;
    a.n[0] = 1;
    a.n[1] = blk;
    a.b[0] = excl;
    let st = pg_op(5, &mut a, err);
    if st.is_ok() {
        *got = a.b[1];
    }
    st
}

pub(crate) fn unlock_page(rel: *mut c_void, blk: u32, excl: bool) {
    // SAFETY: `UnlockPage` is non-throwing for a held page lock.
    unsafe { UnlockPage(rel, blk, if excl { 7 } else { 5 }) };
}

pub(crate) fn current_mcxt() -> *mut c_void {
    let mut a = SiftF1PgArgs::default();
    a.n[0] = 3;
    pg_query(7, &mut a);
    a.p[0]
}

pub(crate) fn switch_mcxt(cx: *mut c_void) -> *mut c_void {
    let mut a = SiftF1PgArgs::default();
    a.n[0] = 4;
    a.p[1] = cx;
    pg_query(7, &mut a);
    a.p[0]
}

pub(crate) fn visit_phase(which: u32) {
    let mut a = SiftF1PgArgs::default();
    a.n[0] = 8;
    a.n[1] = which;
    pg_query(7, &mut a);
}

#[inline]
pub(crate) fn read_next_xid() -> u32 {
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

pub(crate) fn raise_damage_data(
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
    let mut a = SiftF1PgArgs::default();
    a.p[0] = rel;
    a.p[1] = cm.as_ptr().cast_mut().cast();
    a.p[2] = cd
        .as_ref()
        .map_or(ptr::null_mut(), |c| c.as_ptr().cast_mut().cast());
    a.p[3] = ch
        .as_ref()
        .map_or(ptr::null_mut(), |c| c.as_ptr().cast_mut().cast());
    a.n[0] = n0;
    pg_op(13, &mut a, err)
}

pub(crate) fn raise_damage_index(
    rel: *mut c_void,
    msg: &str,
    detail: Option<&str>,
    hint: Option<&str>,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    raise_damage_op(1, rel, msg, detail, hint, err)
}

pub(crate) fn raise_seg_corrupt(
    rel: *mut c_void,
    generation: u64,
    msg: &str,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let cm = cstr_tmp(msg);
    let mut a = SiftF1PgArgs::default();
    a.p[0] = rel;
    a.p[1] = cm.as_ptr().cast_mut().cast();
    a.u[0] = generation;
    a.n[0] = 2;
    pg_op(13, &mut a, err)
}

pub(crate) fn raise_store_corrupt(rel: *mut c_void, msg: &str, err: *mut SiftErrBuf) -> SiftStatus {
    let cm = cstr_tmp(msg);
    let mut a = SiftF1PgArgs::default();
    a.p[0] = rel;
    a.p[1] = cm.as_ptr().cast_mut().cast();
    a.n[0] = 3;
    pg_op(13, &mut a, err)
}

pub(crate) fn raise_ereport(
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
    let mut a = SiftF1PgArgs::default();
    a.p[1] = cm.as_ptr().cast_mut().cast();
    a.p[2] = cd
        .as_ref()
        .map_or(ptr::null_mut(), |c| c.as_ptr().cast_mut().cast());
    a.p[3] = ch
        .as_ref()
        .map_or(ptr::null_mut(), |c| c.as_ptr().cast_mut().cast());
    a.i[0] = elevel;
    a.n[0] = 4;
    a.n[1] = sqlstate;
    pg_op(13, &mut a, err)
}

pub(crate) fn quote_ident_str(
    rel: *mut c_void,
    qualified: bool,
    err: *mut SiftErrBuf,
) -> Result<String, SiftStatus> {
    let mut a = SiftF1PgArgs::default();
    a.p[0] = rel;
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
pub(crate) fn check_page_rs(
    rel: *mut c_void,
    buf: i32,
    ptype: u32,
    generation: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards to `sift_rs_f1_store_check_page` with valid PG relation and buffer.
    unsafe {
        crate::r3_f1_ct_ffi::core_store::sift_rs_f1_store_check_page(
            rel,
            buf,
            ptype as u16,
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
pub(crate) fn sift_f1c_unlock_buf(buf: i32) {
    // SAFETY: caller owns a locked buffer.
    unsafe { LockBuffer(buf, PG_BUF_UNLOCK as c_int) };
}

pub(crate) unsafe fn sift_f1c_buf_copy_page(buf: i32, dst: *mut u8) {
    let info = buf_page_info(buf);
    if !info.page.is_null() && !dst.is_null() {
        // SAFETY: `info.page` and `dst` are valid BLCKSZ page buffers.
        unsafe { ptr::copy_nonoverlapping(info.page, dst, crate::r3_f1_ct_ffi::SIFT_BLCKSZ) };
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
            ptr::copy_nonoverlapping(info.page, page_out, crate::r3_f1_ct_ffi::SIFT_BLCKSZ);
        }
        if let Some(p) = layout_ok_out.as_mut() {
            *p = info.layout_ok;
        }
    }
}

pub(crate) fn sift_f1c_dirchain_cache_register() {
    let mut a = SiftF1PgArgs::default();
    a.n[0] = 0;
    pg_query(5, &mut a);
}

pub(crate) fn sift_f1c_dir_memo_cache_register() {
    let mut a = SiftF1PgArgs::default();
    a.n[0] = 1;
    pg_query(5, &mut a);
}

pub(crate) fn sift_f1c_limit_max_segments(def: i64) -> i64 {
    let mut a = SiftF1PgArgs::default();
    a.i[0] = def;
    pg_query(3, &mut a);
    a.i[0]
}

pub(crate) fn open_idx_op(
    relid: u32,
    must_exist: bool,
    lock: i64,
    err: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    let mut oa = SiftF1PgArgs::default();
    oa.n[0] = 12;
    oa.n[2] = relid;
    oa.b[0] = must_exist;
    oa.i[0] = lock;
    let st = pg_op(18, &mut oa, err);
    if st.is_ok() { Ok(oa.p[1]) } else { Err(st) }
}

pub(crate) fn close_idx_op(idx: *mut c_void, lock: i64, err: *mut SiftErrBuf) {
    let mut ca = SiftF1PgArgs::default();
    ca.n[0] = 13;
    ca.p[0] = idx;
    ca.i[0] = lock;
    let _ = pg_op(18, &mut ca, err);
}

pub(crate) fn col_rel_key_info(index: *mut c_void) -> (*mut c_void, c_int) {
    let mut r = ptr::null_mut();
    // SAFETY: calls PG leaf op 18/19 inside `pg_rs_call`.
    unsafe {
        crate::r3_core_ffi::pg_rs_call(index, |eb| {
            let mut a = SiftF1PgArgs::default();
            a.n[0] = 19;
            a.p[0] = index;
            let st = pg_op(18, &mut a, eb);
            if st.is_ok() {
                r = a.p[1];
            }
            st
        });
    }
    let mut ca = SiftF1PgArgs::default();
    ca.n[0] = 18;
    ca.p[0] = r;
    pg_query(7, &mut ca);
    (ca.p[1], ca.i[0] as c_int)
}

pub(crate) fn cseg_open_op(
    rel: *mut c_void,
    entry: *const c_void,
    mcxt: *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    let mut oa = SiftF1PgArgs::default();
    oa.n[0] = 4;
    oa.p[0] = rel;
    oa.p[1] = entry.cast_mut();
    oa.p[3] = mcxt;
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
    let mut a = SiftF1PgArgs::default();
    a.p[0] = rel;
    a.p[1] = src.cast_mut().cast();
    a.i[0] = i64::from(buf);
    a.u[0] = off as u64;
    a.u[1] = len as u64;
    a.n[0] = 9;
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
    crate::r3_core_ffi::st_try!(read_buf_op(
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
    let mut da = SiftF1PgArgs::default();
    da.n[0] = 19;
    da.p[0] = st_rel;
    pg_query(7, &mut da);
    Ok(da.p[1])
}

pub(crate) fn read_buf_mode(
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

pub(crate) fn wt_open_op(
    rel: *mut c_void,
    mode: u32,
    err: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    let mut wa = SiftF1PgArgs::default();
    wa.n[0] = 11;
    wa.n[1] = mode;
    wa.p[0] = rel;
    let st = pg_op(5, &mut wa, err);
    if st.is_ok() { Ok(wa.p[1]) } else { Err(st) }
}

pub(crate) fn wt_finish_op(wt: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    let mut fa = SiftF1PgArgs::default();
    fa.n[0] = 9;
    fa.p[0] = wt;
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

pub(crate) fn dir_test_op(n0: u32, b0: bool, err: *mut SiftErrBuf) -> SiftStatus {
    let mut da = SiftF1PgArgs::default();
    da.n[0] = n0;
    da.b[0] = b0;
    pg_op(16, &mut da, err)
}
