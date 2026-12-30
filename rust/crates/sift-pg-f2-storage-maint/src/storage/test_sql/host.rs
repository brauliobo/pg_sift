pub use crate::abi::consts::{LOCK_ACCESS_SHARE, LOCK_NO};
use crate::f2::storage::test_sql::requests;
use core::ffi::{CStr, c_char, c_void};
use core::ptr;
use sift_abi::{HostCallInfo, HostRel};
use sift_host::SiftError;
pub const LOCK_ROW_EXCL: i64 = 3;
pub const TEST_SHARE_UPDATE_EXCLUSIVE_LOCK: i64 = 4;
pub const LOCK_SHARE: i64 = 5;
pub const TEST_ACCESS_EXCLUSIVE_LOCK: i64 =
    sift_pg_base::abi::consts_shared::LOCK_ACCESS_EXCL as i64;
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
pub(crate) use crate::f2::manifest::common::internal_err as err_msg;
pub fn err_param(msg: impl Into<String>) -> SiftError {
    SiftError::invalid(msg)
}
pub fn err_null(msg: impl Into<String>) -> SiftError {
    SiftError::new(sift_host::SiftErrorKind::HostSqlState {
        sqlstate: 2 | (2 << 6) | (4 << 24),
        msg: msg.into(),
        detail: String::new(),
        hint: String::new(),
    })
}
pub fn err_unsupported(msg: impl Into<String>, hint: impl Into<String>) -> SiftError {
    SiftError::unsupported(msg, hint)
}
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
    let c = requests::TextDatum {
        bytes: (s.as_ptr().cast_mut()).cast(),
        length_or_datum: s.len() as u64,
    }
    .run()?;
    Ok(c.length_or_datum)
}
pub fn datum_bytea(b: &[u8]) -> Result<u64, SiftError> {
    let c = requests::ByteaDatum {
        bytes: (b.as_ptr().cast_mut()).cast(),
        length_or_datum: b.len() as u64,
    }
    .run()?;
    Ok(c.length_or_datum)
}
pub fn datum_i64_array(vals: &[i64]) -> Result<u64, SiftError> {
    let ds: Vec<u64> = vals.iter().map(|&v| d_i64(v)).collect();
    let c = requests::IntegerArray {
        values: (ds.as_ptr().cast_mut()).cast(),
        count: ds.len() as i64,
        ..Default::default()
    }
    .run()?;
    Ok(c.datum)
}
pub fn datum_record(
    fcinfo: *mut HostCallInfo,
    vals: &[u64],
    nulls: &[bool],
) -> Result<u64, SiftError> {
    let c = requests::RecordDatum {
        fcinfo: (fcinfo).cast(),
        values: (vals.as_ptr().cast_mut()).cast(),
        nulls: (nulls.as_ptr().cast_mut()).cast(),
        ..Default::default()
    }
    .run()?;
    Ok(c.datum)
}
pub fn datum_record_i64s(fcinfo: *mut HostCallInfo, vals: &[i64]) -> Result<u64, SiftError> {
    let ds: Vec<u64> = vals.iter().map(|&v| d_i64(v)).collect();
    let nulls = vec![false; vals.len()];
    datum_record(fcinfo, &ds, &nulls)
}
pub fn srf_begin(fcinfo: *mut HostCallInfo) -> Result<*mut c_void, SiftError> {
    let c = requests::BeginSet {
        fcinfo: (fcinfo).cast(),
        ..Default::default()
    }
    .run()?;
    Ok(c.result.cast())
}
pub fn srf_put(
    rsi: *mut sift_abi::handles::ReturnSetInfo,
    vals: &[u64],
    nulls: &[bool],
) -> Result<(), SiftError> {
    let mut c = requests::AppendRow {
        result: (rsi).cast(),
        values: (vals.as_ptr().cast_mut()).cast(),
        nulls: (nulls.as_ptr().cast_mut()).cast(),
    };
    c.call()
}
pub fn datum_itemptr(tid: u64) -> Result<u64, SiftError> {
    let c = requests::ItemPointer { tid }.run()?;
    Ok(c.tid)
}
pub fn datum_payload_text(has_path: bool, is_num: bool, bytes: &[u8]) -> Result<u64, SiftError> {
    let c = requests::PayloadText {
        bytes: (bytes.as_ptr().cast_mut()).cast(),
        length_or_datum: bytes.len() as u64,
        path: has_path,
        numeric: is_num,
    }
    .run()?;
    Ok(c.length_or_datum)
}
pub fn run_subxact(kind: i32, rel: *mut HostRel, mode: i32, check: bool) -> Result<u64, SiftError> {
    let c = requests::Subtransaction {
        relation: (rel).cast(),
        kind: i64::from(kind),
        mode: i64::from(mode),
        check,
        ..Default::default()
    }
    .run()?;
    Ok(c.result)
}
pub fn arg_raw(fcinfo: *mut HostCallInfo, idx: i32) -> Result<(u64, bool, i32), SiftError> {
    let c = requests::Argument {
        fcinfo: (fcinfo).cast(),
        index: i64::from(idx),
        ..Default::default()
    }
    .run()?;
    Ok((c.datum, c.is_null, c.nargs as i32))
}
pub fn arg_oid(fcinfo: *mut HostCallInfo, idx: i32) -> Result<u32, SiftError> {
    Ok(arg_raw(fcinfo, idx)?.0 as u32)
}
pub fn arg_i32(fcinfo: *mut HostCallInfo, idx: i32) -> Result<i32, SiftError> {
    Ok(arg_raw(fcinfo, idx)?.0 as i32)
}
pub fn arg_i64(fcinfo: *mut HostCallInfo, idx: i32) -> Result<i64, SiftError> {
    Ok(arg_raw(fcinfo, idx)?.0 as i64)
}
pub fn arg_f64(fcinfo: *mut HostCallInfo, idx: i32) -> Result<f64, SiftError> {
    Ok(f64::from_bits(arg_raw(fcinfo, idx)?.0))
}
pub fn arg_bool(fcinfo: *mut HostCallInfo, idx: i32) -> Result<bool, SiftError> {
    Ok(arg_raw(fcinfo, idx)?.0 != 0)
}
pub fn arg_opt_i64(fcinfo: *mut HostCallInfo, idx: i32) -> Result<Option<i64>, SiftError> {
    let (v, isnull, _) = arg_raw(fcinfo, idx)?;
    Ok((!isnull).then_some(v as i64))
}
pub fn arg_opt_bool(fcinfo: *mut HostCallInfo, idx: i32) -> Result<Option<bool>, SiftError> {
    let (v, isnull, _) = arg_raw(fcinfo, idx)?;
    Ok((!isnull).then_some(v != 0))
}
pub fn arg_bytes(fcinfo: *mut HostCallInfo, idx: i32) -> Result<Vec<u8>, SiftError> {
    let c = requests::TextArgument {
        fcinfo: (fcinfo).cast(),
        index: i64::from(idx),
        ..Default::default()
    }
    .run()?;
    let n = c.length as usize;
    if n == 0 || c.data.is_null() {
        return Ok(Vec::new());
    }
    Ok(unsafe { sift_pg_base::guard::opt_slice(c.data.cast::<u8>(), n) }.to_vec())
}
pub fn arg_string(fcinfo: *mut HostCallInfo, idx: i32) -> Result<String, SiftError> {
    let bytes = arg_bytes(fcinfo, idx)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}
fn array_argument(
    fcinfo: *mut sift_abi::HostCallInfo,
    idx: i32,
    text_array: bool,
) -> Result<requests::ArrayArgument, SiftError> {
    let (_, isnull, _) = arg_raw(fcinfo, idx)?;
    if isnull {
        return Ok(Default::default());
    }
    let c = requests::ArrayArgument {
        fcinfo: (fcinfo).cast(),
        index: i64::from(idx),
        text_array: i64::from(text_array),
        ..Default::default()
    }
    .run()?;
    Ok(c)
}
pub fn arg_array_copy<T: Copy>(
    fcinfo: *mut HostCallInfo,
    idx: i32,
) -> Result<(Vec<T>, bool), SiftError> {
    let c = array_argument(fcinfo, idx, false)?;
    let n = c.count as usize;
    if n == 0 || c.elements.is_null() {
        return Ok((Vec::new(), c.has_nulls));
    }
    let s = unsafe {
        {
            let ptr: *const T = c.elements.cast();
            sift_pg_base::guard::opt_slice(ptr, n)
        }
    };
    Ok((s.to_vec(), c.has_nulls))
}
pub fn arg_text_array(fcinfo: *mut HostCallInfo, idx: i32) -> Result<Vec<String>, SiftError> {
    let c = array_argument(fcinfo, idx, true)?;
    let n = c.count as usize;
    if n == 0 || c.elements.is_null() {
        return Ok(Vec::new());
    }
    let ds = unsafe {
        {
            let ptr: *const u64 = c.elements.cast();
            sift_pg_base::guard::opt_slice(ptr, n)
        }
    };
    let mut out = Vec::with_capacity(n);
    for &d in ds {
        let sc = requests::CString {
            datum: d,
            ..Default::default()
        }
        .run()?;
        if sc.text.is_null() {
            out.push(String::new());
        } else {
            let cs = unsafe { CStr::from_ptr(sc.text.cast::<c_char>()) };
            out.push(cs.to_string_lossy().into_owned());
        }
    }
    Ok(out)
}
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
    let mut c = requests::Usage::default();
    c.call()?;
    Ok(PgUsage {
        shared_blks_hit: c.hits,
        shared_blks_read: c.reads,
        shared_blks_dirtied: c.dirtied,
        shared_blks_written: c.written,
        temp_blks_read: c.temp_reads,
        temp_blks_written: c.temp_writes,
        wal_bytes: c.wal_bytes,
    })
}
#[derive(Copy, Clone, Debug)]
pub struct PgXactCtx {
    pub cur_xid: u32,
    pub top_fxid: u64,
    pub next_fxid: u64,
    pub snap: *mut sift_abi::HostSnap,
    pub cur_cx: *mut sift_abi::HostMemCtx,
    pub db_id: u32,
    pub sub_xid: u32,
}
pub fn pg_xact_ctx(flags: i64) -> Result<PgXactCtx, SiftError> {
    let c = requests::Transaction {
        flags,
        ..Default::default()
    }
    .run()?;
    Ok(PgXactCtx {
        cur_xid: c.xid as u32,
        top_fxid: c.top_xid,
        next_fxid: c.next_xid,
        snap: c.snapshot.cast(),
        cur_cx: c.context.cast(),
        db_id: c.database as u32,
        sub_xid: c.sub_xid as u32,
    })
}
#[derive(Clone, Debug)]
pub struct TestRelationInfo {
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
    pub resolved_major: i64,
}
pub fn rel_info(rel: *mut HostRel, resolve_major: bool) -> Result<TestRelationInfo, SiftError> {
    let mut c = requests::RelationInfo {
        relation: (rel).cast(),
        ..Default::default()
    };
    c.resolve_major = resolve_major;
    c.call()?;
    let name = if c.name.is_null() {
        String::new()
    } else {
        unsafe { CStr::from_ptr(c.name.cast::<c_char>()) }
            .to_string_lossy()
            .into_owned()
    };
    Ok(TestRelationInfo {
        relid: c.oid as u32,
        indrelid: c.heap as u32,
        relkind: c.kind,
        nblocks: c.blocks as u32,
        local_bufs: c.local,
        lock_db_id: c.database as u32,
        lock_rel_id: c.lock_id as u32,
        locator_ptr: c.locator.cast(),
        name,
        is_col_index: c.column_index,
        resolved_major: c.major,
    })
}
#[derive(Debug)]
pub struct RelGuard {
    rel: *mut HostRel,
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
        let mut c = requests::OpenRelation {
            oid: u64::from(oid),
            lock,
            kind: open_kind,
            ..Default::default()
        };
        c.call()?;
        let g = Self {
            rel: c.relation.cast(),
            close_kind,
            close_lock,
        };
        if open_kind == REL_OPEN_COL_INDEX {
            let info = rel_info(g.rel, true)?;
            if info.resolved_major != F2T_FORMAT2_MAJOR {
                let name = info.name;
                let mut cc = requests::CloseRelation {
                    relation: (g.rel).cast(),
                    lock,
                    kind: REL_CLOSE_REL,
                };
                let _ = cc.call();
                core::mem::forget(g);
                return Err(err_unsupported(
                    format!("sift_col index \"{name}\" is not in format major 2"),
                    "",
                ));
            }
        }
        Ok(g)
    }
    pub fn open_index(
        fcinfo: *mut HostCallInfo,
        lock: i64,
        close_lock: i64,
    ) -> Result<Self, SiftError> {
        Self::open(
            arg_oid(fcinfo, 0)?,
            lock,
            REL_OPEN_INDEX,
            REL_CLOSE_INDEX,
            close_lock,
        )
    }
    pub fn open_col_index(
        fcinfo: *mut HostCallInfo,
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
    pub fn open_raw(
        fcinfo: *mut HostCallInfo,
        lock: i64,
        close_lock: i64,
    ) -> Result<Self, SiftError> {
        Self::open(
            arg_oid(fcinfo, 0)?,
            lock,
            REL_OPEN_RAW,
            REL_CLOSE_REL,
            close_lock,
        )
    }
    #[inline]
    pub fn raw(&self) -> *mut HostRel {
        self.rel
    }
    #[inline]
    pub fn into_raw(self) -> *mut HostRel {
        let r = self.rel;
        core::mem::forget(self);
        r
    }
}
impl Drop for RelGuard {
    fn drop(&mut self) {
        if !self.rel.is_null() {
            let mut c = requests::CloseRelation {
                relation: (self.rel).cast(),
                lock: self.close_lock,
                kind: self.close_kind,
            };
            let _ = c.call();
            self.rel = ptr::null_mut();
        }
    }
}
#[derive(Debug)]
pub struct BufPin {
    pub buf: i64,
    pub page: *mut c_void,
    pub data: *mut u8,
    pub used: u64,
}
impl BufPin {
    pub fn read(rel: *mut HostRel, mode: i64, blk: u32, lock: i64) -> Result<Self, SiftError> {
        let mut c = requests::Buffer {
            relation: (rel).cast(),
            mode,
            lock,
            block: u64::from(blk),
            ..Default::default()
        };
        c.call()?;
        Ok(Self {
            buf: c.buffer,
            page: c.page.cast(),
            data: c.data.cast::<u8>(),
            used: c.used,
        })
    }
    pub fn finish(
        mut self,
        dirty: bool,
        seal_page: bool,
        seal_meta_sz: Option<u64>,
        wal_newpage: bool,
    ) -> Result<(), SiftError> {
        let mut c = requests::Buffer {
            mode: 3,
            ..Default::default()
        };
        c.buffer = self.buf;
        c.seal = seal_page;
        c.meta = seal_meta_sz.is_some();
        c.used = seal_meta_sz.unwrap_or(0);
        c.wal = wal_newpage;
        c.dirty = dirty;
        self.buf = 0;
        c.call()
    }
    pub fn into_buf(mut self) -> i64 {
        let b = self.buf;
        self.buf = 0;
        b
    }
}
impl Drop for BufPin {
    fn drop(&mut self) {
        if self.buf != 0 {
            let mut c = requests::Buffer {
                mode: 3,
                ..Default::default()
            };
            c.buffer = self.buf;
            let _ = c.call();
            self.buf = 0;
        }
    }
}
