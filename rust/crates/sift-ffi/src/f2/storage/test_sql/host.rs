//! Safe Rust host adapters and RAII guards over `src/host_pg/f2_test_pg.c`.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::f2d_storage_ffi::err_from_buf;

#[allow(unused_imports)]
pub use crate::abi::consts::LOCK_ACCESS_SHARE;
#[allow(unused_imports)]
pub use crate::abi::consts::LOCK_NO;
pub const LOCK_ROW_EXCL: i64 = 3;
pub const LOCK_SHARE_UPD_EXCL: i64 = 4;
pub const LOCK_SHARE: i64 = 5;
pub const LOCK_EXCL: i64 = 7;
pub const LOCK_ACCESS_EXCL: i64 = 8;

pub const BUF_LOCK_SHARE: i64 = 1;
pub const BUF_LOCK_EXCL: i64 = 2;

pub const REL_OPEN_RAW: i64 = 0;
pub const REL_OPEN_INDEX: i64 = 1;
pub const REL_OPEN_COL_INDEX: i64 = 2;
pub const REL_OPEN_PG_INDEX: i64 = 3;
pub const REL_OPEN_PG_TABLE: i64 = 4;
pub const REL_OPEN_STORE_TEST: i64 = 5;

pub const REL_CLOSE_REL: i64 = 0;
pub const REL_CLOSE_INDEX: i64 = 1;
pub const REL_CLOSE_TABLE: i64 = 2;

pub const RELKIND_INDEX_BYTE: i64 = b'i' as i64;
pub const F2T_FORMAT2_MAJOR: i64 = 2;
pub const F2T_FROZEN_XID: u32 = 2;

/// POD call frame matching `struct F2tCall` in `src/host_pg/f2_test_pg.c`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct F2tCall {
    pub p: [*mut c_void; 6],
    pub i: [i64; 6],
    pub u: [u64; 6],
    pub b: [bool; 4],
}

impl Default for F2tCall {
    fn default() -> Self {
        Self {
            p: [ptr::null_mut(); 6],
            i: [0; 6],
            u: [0; 6],
            b: [false; 4],
        }
    }
}

unsafe extern "C" {
    fn f2t_host_call(op: c_int, c: *mut F2tCall, err: *mut SiftErrBuf) -> SiftStatus;
}

/// Invokes a `SIFT_HOST_TRY`-guarded leaf C/PG operation in `f2_test_pg.c`.
pub fn host_call(op: i32, c: &mut F2tCall) -> Result<(), SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `f2t_host_call` wraps all PG/C work inside `SIFT_HOST_TRY`.
    let st = unsafe { f2t_host_call(op, c, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    Ok(())
}

/// Converts a `SiftStatus` + `SiftErrBuf` from a direct `sift_rs_*`/`sift_r3_*` call.
#[inline]
pub fn check_st(st: SiftStatus, eb: &SiftErrBuf) -> Result<(), SiftError> {
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, eb));
    }
    Ok(())
}

/// Returns a `SiftError::Invariant` (`ERRCODE_INTERNAL_ERROR`) with a formatted message.
pub fn err_msg(msg: impl Into<String>) -> SiftError {
    SiftError::Invariant { msg: msg.into() }
}

/// Returns a `SiftError::InvalidParam` with a formatted message.
pub fn err_param(msg: impl Into<String>) -> SiftError {
    SiftError::InvalidParam { msg: msg.into() }
}

/// Returns a `SiftError::HostSqlState` (`22004`, `ERRCODE_NULL_VALUE_NOT_ALLOWED`).
pub fn err_null(msg: impl Into<String>) -> SiftError {
    SiftError::HostSqlState {
        sqlstate: 2 | (2 << 6) | (4 << 24),
        msg: msg.into(),
        detail: String::new(),
        hint: String::new(),
    }
}

/// Returns a `SiftError::Unsupported` with a formatted message.
pub fn err_unsupported(msg: impl Into<String>, hint: impl Into<String>) -> SiftError {
    SiftError::Unsupported {
        msg: msg.into(),
        detail: String::new(),
        hint: hint.into(),
    }
}

/// SQL return payload from a test function.
#[derive(Copy, Clone, Debug)]
pub enum SqlRet {
    Void,
    Null,
    Datum(u64),
}

impl SqlRet {
    #[inline]
    pub fn bool(v: bool) -> Self {
        Self::Datum(u64::from(v))
    }

    #[inline]
    pub fn i32(v: i32) -> Self {
        Self::Datum(v as i64 as u64)
    }

    #[inline]
    pub fn i64(v: i64) -> Self {
        Self::Datum(v as u64)
    }

    pub fn text(s: &str) -> Result<Self, SiftError> {
        Ok(Self::Datum(datum_text(s)?))
    }

    pub fn bytea(b: &[u8]) -> Result<Self, SiftError> {
        Ok(Self::Datum(datum_bytea(b)?))
    }
}

#[inline]
pub fn d_bool(v: bool) -> u64 {
    u64::from(v)
}

#[inline]
pub fn d_i32(v: i32) -> u64 {
    v as i64 as u64
}

#[inline]
pub fn d_i64(v: i64) -> u64 {
    v as u64
}

pub fn datum_text(s: &str) -> Result<u64, SiftError> {
    let mut c = F2tCall::default();
    c.p[0] = s.as_ptr().cast_mut().cast();
    c.u[0] = s.len() as u64;
    host_call(4, &mut c)?;
    Ok(c.u[0])
}

pub fn datum_bytea(b: &[u8]) -> Result<u64, SiftError> {
    let mut c = F2tCall::default();
    c.p[0] = b.as_ptr().cast_mut().cast();
    c.u[0] = b.len() as u64;
    host_call(5, &mut c)?;
    Ok(c.u[0])
}

pub fn datum_i64_array(vals: &[i64]) -> Result<u64, SiftError> {
    let ds: Vec<u64> = vals.iter().map(|&v| d_i64(v)).collect();
    let mut c = F2tCall::default();
    c.p[0] = ds.as_ptr().cast_mut().cast();
    c.i[0] = ds.len() as i64;
    host_call(6, &mut c)?;
    Ok(c.u[0])
}

pub fn datum_record(fcinfo: *mut c_void, vals: &[u64], nulls: &[bool]) -> Result<u64, SiftError> {
    let mut c = F2tCall::default();
    c.p[0] = fcinfo;
    c.p[1] = vals.as_ptr().cast_mut().cast();
    c.p[2] = nulls.as_ptr().cast_mut().cast();
    host_call(7, &mut c)?;
    Ok(c.u[0])
}

pub fn datum_record_i64s(fcinfo: *mut c_void, vals: &[i64]) -> Result<u64, SiftError> {
    let ds: Vec<u64> = vals.iter().map(|&v| d_i64(v)).collect();
    let nulls = vec![false; vals.len()];
    datum_record(fcinfo, &ds, &nulls)
}

pub fn srf_begin(fcinfo: *mut c_void) -> Result<*mut c_void, SiftError> {
    let mut c = F2tCall::default();
    c.p[0] = fcinfo;
    host_call(8, &mut c)?;
    Ok(c.p[1])
}

pub fn srf_put(rsi: *mut c_void, vals: &[u64], nulls: &[bool]) -> Result<(), SiftError> {
    let mut c = F2tCall::default();
    c.p[0] = rsi;
    c.p[1] = vals.as_ptr().cast_mut().cast();
    c.p[2] = nulls.as_ptr().cast_mut().cast();
    host_call(9, &mut c)
}

pub fn datum_itemptr(tid: u64) -> Result<u64, SiftError> {
    let mut c = F2tCall::default();
    c.u[0] = tid;
    host_call(10, &mut c)?;
    Ok(c.u[0])
}

pub fn datum_payload_text(has_path: bool, is_num: bool, bytes: &[u8]) -> Result<u64, SiftError> {
    let mut c = F2tCall::default();
    c.p[0] = bytes.as_ptr().cast_mut().cast();
    c.u[0] = bytes.len() as u64;
    c.b[0] = has_path;
    c.b[1] = is_num;
    host_call(11, &mut c)?;
    Ok(c.u[0])
}

pub fn run_subxact(kind: i32, rel: *mut c_void, mode: i32, check: bool) -> Result<u64, SiftError> {
    let mut c = F2tCall::default();
    c.p[0] = rel;
    c.i[0] = i64::from(kind);
    c.i[1] = i64::from(mode);
    c.b[0] = check;
    host_call(12, &mut c)?;
    Ok(c.u[0])
}

/// Reads `(raw_datum, is_null, nargs)` for SQL argument `idx`.
pub fn arg_raw(fcinfo: *mut c_void, idx: i32) -> Result<(u64, bool, i32), SiftError> {
    let mut c = F2tCall::default();
    c.p[0] = fcinfo;
    c.i[0] = i64::from(idx);
    host_call(1, &mut c)?;
    Ok((c.u[0], c.b[0], c.i[1] as i32))
}

pub fn arg_oid(fcinfo: *mut c_void, idx: i32) -> Result<u32, SiftError> {
    Ok(arg_raw(fcinfo, idx)?.0 as u32)
}

pub fn arg_i32(fcinfo: *mut c_void, idx: i32) -> Result<i32, SiftError> {
    Ok(arg_raw(fcinfo, idx)?.0 as i32)
}

pub fn arg_i64(fcinfo: *mut c_void, idx: i32) -> Result<i64, SiftError> {
    Ok(arg_raw(fcinfo, idx)?.0 as i64)
}

pub fn arg_f64(fcinfo: *mut c_void, idx: i32) -> Result<f64, SiftError> {
    Ok(f64::from_bits(arg_raw(fcinfo, idx)?.0))
}

pub fn arg_bool(fcinfo: *mut c_void, idx: i32) -> Result<bool, SiftError> {
    Ok(arg_raw(fcinfo, idx)?.0 != 0)
}

pub fn arg_opt_i64(fcinfo: *mut c_void, idx: i32) -> Result<Option<i64>, SiftError> {
    let (v, isnull, _) = arg_raw(fcinfo, idx)?;
    Ok((!isnull).then_some(v as i64))
}

pub fn arg_opt_bool(fcinfo: *mut c_void, idx: i32) -> Result<Option<bool>, SiftError> {
    let (v, isnull, _) = arg_raw(fcinfo, idx)?;
    Ok((!isnull).then_some(v != 0))
}

pub fn arg_bytes(fcinfo: *mut c_void, idx: i32) -> Result<Vec<u8>, SiftError> {
    let mut c = F2tCall::default();
    c.p[0] = fcinfo;
    c.i[0] = i64::from(idx);
    host_call(2, &mut c)?;
    let n = c.u[0] as usize;
    if n == 0 || c.p[1].is_null() {
        return Ok(Vec::new());
    }
    // SAFETY: `op 2` returns valid varlena payload pointer + length.
    Ok(unsafe { slice::from_raw_parts(c.p[1].cast::<u8>(), n) }.to_vec())
}

pub fn arg_string(fcinfo: *mut c_void, idx: i32) -> Result<String, SiftError> {
    let bytes = arg_bytes(fcinfo, idx)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Copies elements of a fixed-width PG array argument (returns `(elems, has_nulls)`).
pub fn arg_array_copy<T: Copy>(fcinfo: *mut c_void, idx: i32) -> Result<(Vec<T>, bool), SiftError> {
    let (_, isnull, _) = arg_raw(fcinfo, idx)?;
    if isnull {
        return Ok((Vec::new(), false));
    }
    let mut c = F2tCall::default();
    c.p[0] = fcinfo;
    c.i[0] = i64::from(idx);
    c.i[1] = 0;
    host_call(3, &mut c)?;
    let n = c.u[0] as usize;
    if n == 0 || c.p[1].is_null() {
        return Ok((Vec::new(), c.b[0]));
    }
    // SAFETY: `ARR_DATA_PTR` points to `n` contiguous `T` elements of the PG array.
    let s = unsafe { slice::from_raw_parts(c.p[1].cast::<T>(), n) };
    Ok((s.to_vec(), c.b[0]))
}

/// Extracts a `text[]` PG array argument into `Vec<String>`.
pub fn arg_text_array(fcinfo: *mut c_void, idx: i32) -> Result<Vec<String>, SiftError> {
    let (_, isnull, _) = arg_raw(fcinfo, idx)?;
    if isnull {
        return Ok(Vec::new());
    }
    let mut c = F2tCall::default();
    c.p[0] = fcinfo;
    c.i[0] = i64::from(idx);
    c.i[1] = 1;
    host_call(3, &mut c)?;
    let n = c.u[0] as usize;
    if n == 0 || c.p[1].is_null() {
        return Ok(Vec::new());
    }
    // SAFETY: `deconstruct_array_builtin` returned `n` valid text Datums.
    let ds = unsafe { slice::from_raw_parts(c.p[1].cast::<u64>(), n) };
    let mut out = Vec::with_capacity(n);
    for &d in ds {
        let mut sc = F2tCall::default();
        sc.u[0] = d;
        host_call(16, &mut sc)?;
        if sc.p[0].is_null() {
            out.push(String::new());
        } else {
            // SAFETY: `TextDatumGetCString` returns a NUL-terminated palloc'd C string.
            let cs = unsafe { CStr::from_ptr(sc.p[0].cast::<c_char>()) };
            out.push(cs.to_string_lossy().into_owned());
        }
    }
    Ok(out)
}

/// Snapshot of PostgreSQL `pgBufferUsage` and `pgWalUsage`.
#[derive(Copy, Clone, Debug, Default)]
pub struct PgUsage {
    pub shared_blks_hit: i64,
    pub shared_blks_read: i64,
    pub shared_blks_dirtied: i64,
    pub shared_blks_written: i64,
    pub temp_blks_read: i64,
    pub temp_blks_written: i64,
    pub wal_bytes: u64,
}

pub fn pg_usage() -> Result<PgUsage, SiftError> {
    let mut c = F2tCall::default();
    host_call(13, &mut c)?;
    Ok(PgUsage {
        shared_blks_hit: c.i[0],
        shared_blks_read: c.i[1],
        shared_blks_dirtied: c.i[2],
        shared_blks_written: c.i[3],
        temp_blks_read: c.i[4],
        temp_blks_written: c.i[5],
        wal_bytes: c.u[0],
    })
}

/// Transaction / snapshot / memory-context snapshot from PG (`flags` controls XID assignment).
#[derive(Copy, Clone, Debug)]
pub struct PgXactCtx {
    pub cur_xid: u32,
    pub top_fxid: u64,
    pub next_fxid: u64,
    pub snap: *mut c_void,
    pub cur_cx: *mut c_void,
    pub db_id: u32,
    pub sub_xid: u32,
}

pub fn pg_xact_ctx(flags: i64) -> Result<PgXactCtx, SiftError> {
    let mut c = F2tCall::default();
    c.i[0] = flags;
    host_call(14, &mut c)?;
    Ok(PgXactCtx {
        cur_xid: c.u[0] as u32,
        top_fxid: c.u[1],
        next_fxid: c.u[2],
        snap: c.p[0],
        cur_cx: c.p[1],
        db_id: c.u[3] as u32,
        sub_xid: c.u[4] as u32,
    })
}

/// Relation metadata queried from PG `Relation`.
#[derive(Clone, Debug)]
pub struct RelInfo {
    pub relid: u32,
    pub indrelid: u32,
    pub relkind: i64,
    pub nblocks: u32,
    pub local_bufs: bool,
    pub lock_db_id: u32,
    pub lock_rel_id: u32,
    pub locator_ptr: *mut c_void,
    pub name: String,
    pub is_col_index: bool,
    pub col_format_major: i64,
    pub resolved_major: i64,
}

pub fn rel_info(rel: *mut c_void, resolve_major: bool) -> Result<RelInfo, SiftError> {
    let mut c = F2tCall::default();
    c.p[0] = rel;
    c.b[2] = resolve_major;
    host_call(22, &mut c)?;
    let name = if c.p[2].is_null() {
        String::new()
    } else {
        // SAFETY: `RelationGetRelationName` returns a NUL-terminated C string.
        unsafe { CStr::from_ptr(c.p[2].cast::<c_char>()) }
            .to_string_lossy()
            .into_owned()
    };
    Ok(RelInfo {
        relid: c.u[0] as u32,
        indrelid: c.u[1] as u32,
        relkind: c.i[0],
        nblocks: c.u[2] as u32,
        local_bufs: c.b[0],
        lock_db_id: c.u[3] as u32,
        lock_rel_id: c.u[4] as u32,
        locator_ptr: c.p[1],
        name,
        is_col_index: c.b[1],
        col_format_major: c.i[1],
        resolved_major: c.i[2],
    })
}

/// RAII guard for an open PostgreSQL `Relation` (auto-closes on drop).
#[derive(Debug)]
pub struct RelGuard {
    rel: *mut c_void,
    close_kind: i64,
    close_lock: i64,
}

impl RelGuard {
    pub fn open(
        oid: u32,
        lock: i64,
        open_kind: i64,
        close_kind: i64,
        close_lock: i64,
    ) -> Result<Self, SiftError> {
        let mut c = F2tCall::default();
        c.u[0] = u64::from(oid);
        c.i[0] = lock;
        c.i[1] = open_kind;
        host_call(20, &mut c)?;
        let g = Self {
            rel: c.p[0],
            close_kind,
            close_lock,
        };
        if open_kind == REL_OPEN_COL_INDEX {
            let info = rel_info(g.rel, true)?;
            if info.resolved_major != F2T_FORMAT2_MAJOR {
                let name = info.name;
                let mut cc = F2tCall::default();
                cc.p[0] = g.rel;
                cc.i[0] = lock;
                cc.i[1] = REL_CLOSE_REL;
                let _ = host_call(21, &mut cc);
                core::mem::forget(g);
                return Err(err_unsupported(
                    format!("sift_col index \"{name}\" is not in format major 2"),
                    "",
                ));
            }
        }
        Ok(g)
    }

    pub fn open_index(fcinfo: *mut c_void, lock: i64, close_lock: i64) -> Result<Self, SiftError> {
        Self::open(
            arg_oid(fcinfo, 0)?,
            lock,
            REL_OPEN_INDEX,
            REL_CLOSE_INDEX,
            close_lock,
        )
    }

    pub fn open_col_index(
        fcinfo: *mut c_void,
        lock: i64,
        close_lock: i64,
    ) -> Result<Self, SiftError> {
        Self::open(
            arg_oid(fcinfo, 0)?,
            lock,
            REL_OPEN_COL_INDEX,
            REL_CLOSE_INDEX,
            close_lock,
        )
    }

    pub fn open_raw(fcinfo: *mut c_void, lock: i64, close_lock: i64) -> Result<Self, SiftError> {
        Self::open(
            arg_oid(fcinfo, 0)?,
            lock,
            REL_OPEN_RAW,
            REL_CLOSE_REL,
            close_lock,
        )
    }

    #[inline]
    pub fn raw(&self) -> *mut c_void {
        self.rel
    }

    /// Transfers ownership of the open `Relation` out of the guard without closing.
    #[inline]
    pub fn into_raw(self) -> *mut c_void {
        let r = self.rel;
        core::mem::forget(self);
        r
    }
}

impl Drop for RelGuard {
    fn drop(&mut self) {
        if !self.rel.is_null() {
            let mut c = F2tCall::default();
            c.p[0] = self.rel;
            c.i[0] = self.close_lock;
            c.i[1] = self.close_kind;
            let _ = host_call(21, &mut c);
            self.rel = ptr::null_mut();
        }
    }
}

/// Pinned & locked PG buffer guard (auto-unlocks/releases on drop if not finished).
#[derive(Debug)]
pub struct BufPin {
    pub buf: i64,
    pub page: *mut c_void,
    pub data: *mut u8,
    pub used: u64,
}

impl BufPin {
    /// `mode`: 0 = `sift_blk_read`, 1 = `ReadBuffer+LockBuffer`, 2 = `sift_col_meta_lock`.
    pub fn read(rel: *mut c_void, mode: i64, blk: u32, lock: i64) -> Result<Self, SiftError> {
        let mut c = F2tCall::default();
        c.p[0] = rel;
        c.i[0] = mode;
        c.i[1] = lock;
        c.u[0] = u64::from(blk);
        host_call(23, &mut c)?;
        Ok(Self {
            buf: c.i[2],
            page: c.p[1],
            data: c.p[2].cast::<u8>(),
            used: c.u[1],
        })
    }

    /// Marks dirty / seals / WAL-logs according to flags and releases the buffer.
    pub fn finish(
        mut self,
        dirty: bool,
        seal_page: bool,
        seal_meta_sz: Option<u64>,
        wal_newpage: bool,
    ) -> Result<(), SiftError> {
        let mut c = F2tCall::default();
        c.i[0] = 3;
        c.i[2] = self.buf;
        c.b[0] = seal_page;
        c.b[1] = seal_meta_sz.is_some();
        c.u[1] = seal_meta_sz.unwrap_or(0);
        c.b[2] = wal_newpage;
        c.b[3] = dirty;
        self.buf = 0;
        host_call(23, &mut c)
    }

    /// Transfers raw buffer handle to an `XlogGuard` (which unlocks/releases on `sift_xlog_done`).
    pub fn into_buf(mut self) -> i64 {
        let b = self.buf;
        self.buf = 0;
        b
    }
}

impl Drop for BufPin {
    fn drop(&mut self) {
        if self.buf != 0 {
            let mut c = F2tCall::default();
            c.i[0] = 3;
            c.i[2] = self.buf;
            let _ = host_call(23, &mut c);
            self.buf = 0;
        }
    }
}
