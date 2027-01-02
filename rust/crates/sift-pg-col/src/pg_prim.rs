use core::ffi::{c_char, c_int, c_void};
use sift_abi::{HostCallInfo, HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::cstr::{cstr_bytes, cstring_lossy};
pub use sift_pg_base::pg::pg_try_eb;
use sift_pg_base::pg::{CallArgs, externs as pg_externs, guard, server as pg_server};
use sift_pg_base::sys as pg_sys;
use sift_pg_sys::pg as sys;
use std::ffi::CString;

#[inline]
pub const fn sift_cpg_f8_datum(v: f64) -> usize {
    v.to_bits() as usize
}

/// `bytes` (at least one) of `cx`, or of the current context without one. PostgreSQL reports its own error when it has
/// no room: these callers keep its SQLSTATE and text.
pub fn sift_cpg_palloc(cx: Option<&HostMemCtx>, bytes: usize, zero: bool) -> Result<*mut u8, SiftError> {
    // SAFETY: the context is live, and the body owns no value.
    Ok(guard(|| unsafe {
        let cx = cx.map_or(pg_externs::CurrentMemoryContext, HostMemCtx::as_ptr);
        let alloc = if zero { pg_server::MemoryContextAllocZero } else { pg_server::MemoryContextAlloc };
        alloc(cx, bytes.max(1))
    })?)
}

pub fn sift_cpg_tid_datum(blk: u32, off: u16) -> Result<usize, SiftError> {
    use sift_abi::ffi::CItemPointerData;
    let tid = sift_cpg_palloc(None, size_of::<CItemPointerData>(), false)?.cast::<CItemPointerData>();
    // SAFETY: a new allocation of that size.
    unsafe { tid.write(CItemPointerData::new(blk, off)) };
    Ok(tid as usize)
}

pub fn sift_cpg_int4_array_datum(vals: &[i32]) -> Result<usize, SiftError> {
    array_datum(vals.iter().map(|&v| sift_abi::datum::from_i32(v)).collect(), sift_abi::pg::INT4OID)
}

pub fn sift_cpg_int8_array_datum(vals: &[i64]) -> Result<usize, SiftError> {
    array_datum(vals.iter().map(|&v| v as usize).collect(), sift_abi::pg::INT8OID)
}

fn array_datum(mut datums: Vec<usize>, oid: u32) -> Result<usize, SiftError> {
    let n = datums.len() as c_int;
    // SAFETY: the array takes a copy of the by-value datums.
    Ok(guard(|| unsafe { pg_externs::construct_array_builtin(datums.as_mut_ptr(), n, oid) })? as usize)
}

/// Appends a row to a materialized result.
///
/// # Safety
/// `vals` and `nulls` have one entry for each column of `rsi`, of its type.
pub fn sift_cpg_srf_put(rsi: &sys::ReturnSetInfo, vals: &[usize], nulls: &[bool]) -> Result<(), SiftError> {
    let (vals, nulls) = (vals.as_ptr().cast_mut(), nulls.as_ptr().cast_mut());
    // SAFETY: the caller upholds the contract.
    Ok(guard(|| unsafe { pg_server::tuplestore_putvalues(rsi.setResult, rsi.setDesc.cast(), vals, nulls) })?)
}

/// # Safety
/// Argument `i` is a `text` value.
pub fn sift_cpg_arg_cstr(fcinfo: &HostCallInfo, i: usize) -> Result<CString, SiftError> {
    let datum = fcinfo.args().arg::<i64>(i).ok_or_else(|| SiftError::invalid("missing text argument"))?;
    // SAFETY: the caller upholds the contract.
    let text = guard(|| unsafe { sys::text_to_cstring(datum as *const _) })?;
    // SAFETY: a new C string.
    Ok(cstring_lossy(unsafe { cstr_bytes(text) }))
}

pub fn sift_cpg_get_attname(relid: u32, att: i16) -> Result<CString, SiftError> {
    // SAFETY: it raises for a column that does not exist.
    let name = guard(|| unsafe { sys::get_attname(relid, att, false) })?;
    // SAFETY: a new C string.
    Ok(cstring_lossy(unsafe { cstr_bytes(name) }))
}

#[inline]
pub fn text_datum_bytes(bytes: &[u8]) -> Result<usize, SiftError> {
    let len = c_int::try_from(bytes.len()).map_err(|_| SiftError::invalid("text is too long"))?;
    // SAFETY: `len` bytes of the slice are copied.
    Ok(guard(|| unsafe { pg_server::cstring_to_text_with_len(bytes.as_ptr().cast(), len) })? as usize)
}

#[cfg(feature = "testing")]
unsafe extern "C" {
    pub fn sift_col_test_inval(idx: &HostRel);
}
pub use sift_pg_base::pg::mcxt::{mcxt_current as sift_cpg_mcxt_current, mcxt_switch as sift_cpg_mcxt_switch};

unsafe extern "C" {
    pub fn sift_cpg_mcxt_create(
        parent: Option<&HostMemCtx>,
        name: *const c_char,
        small: bool,
        out: *mut *mut HostMemCtx,
        err: &mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_cpg_mem_assert(tag: *const c_char, cx: &HostMemCtx, budget: usize, err: &mut SiftErrBuf) -> SiftStatus;
    pub fn sift_cpg_ereport_msg(
        elevel: c_int,
        msg: *const c_char,
        detail: *const c_char,
        hint: *const c_char,
        err: &mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_cpg_store_new_gen(index: &HostRel, out: &mut u64, err: &mut SiftErrBuf) -> SiftStatus;
    pub fn sift_cpg_store_imm_extents(
        index: &HostRel,
        e: &crate::host::types::agg::SiftSegEntry,
        next_out: &mut c_int,
        out: *mut *mut sift_pg_core::sys::root::extent::SiftExtent,
        err: &mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_cpg_wt_release(
        wt: *mut c_void,
        rel: *const sift_pg_core::sys::root::extent::SiftExtent,
        nrel: c_int,
        err: &mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_cpg_mcxt_register_drop(
        cx: Option<&HostMemCtx>,
        ptr: *mut c_void,
        drop_fn: unsafe extern "C" fn(*mut c_void),
        slot_out: *mut *mut c_void,
        err: &mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_cpg_mcxt_disarm_drop(slot: *mut sift_abi::HostSlot);
    pub fn sift_cpg_tuple_form_datum(
        fcinfo: &HostCallInfo,
        vals: *const usize,
        nulls: *const bool,
        out: &mut usize,
        err: &mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_cpg_rel_must_exist(oid: u32, out: &mut u32, err: &mut SiftErrBuf) -> SiftStatus;
    pub fn sift_cpg_col_open_index(oid: u32, mode: c_int, out: *mut *mut HostRel, err: &mut SiftErrBuf) -> SiftStatus;
    pub fn sift_cpg_maint_lock(rel: &HostRel, wait: bool, out: &mut bool, err: &mut SiftErrBuf) -> SiftStatus;
    pub fn sift_cpg_maint_unlock(rel: &HostRel, err: &mut SiftErrBuf) -> SiftStatus;
    pub fn sift_cpg_dir_read(
        rel: &HostRel,
        snap_out: *mut *mut sift_abi::handles::SiftDirSnapshot,
        segs_out: *mut *mut crate::host::types::agg::SiftSegEntry,
        nsegs_out: *mut c_int,
        ver_out: *mut u64,
        meta_out: *mut *mut sift_abi::handles::SiftMetaPageData,
        err: &mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_cpg_dir_free(snap: *mut sift_abi::handles::SiftDirSnapshot);
    pub fn sift_cpg_result_row(
        fcinfo: &HostCallInfo,
        vals: *const usize,
        nulls: *const bool,
        out: &mut usize,
        err: &mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_cpg_arg_tid(fcinfo: &HostCallInfo, i: c_int, blk: &mut u32, off: &mut u16);
    pub fn sift_cpg_arg_i64_array(
        fcinfo: &HostCallInfo,
        i: c_int,
        vals_out: *mut *mut usize,
        nulls_out: *mut *mut bool,
        n_out: *mut c_int,
        err: &mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_cpg_mem_budget(kind: c_int, npart: c_int, div: c_int) -> usize;
    pub fn sift_cpg_wt_begin(index: &HostRel, mode: c_int, out: *mut *mut c_void, err: &mut SiftErrBuf) -> SiftStatus;
    pub fn sift_cpg_wt_expect(wt: *mut c_void, bytes: u64);
    pub fn sift_cpg_wt_finish(wt: *mut c_void, err: &mut SiftErrBuf) -> SiftStatus;
    pub fn sift_cpg_log_maint(
        index: &HostRel,
        what: *const c_char,
        start: i64,
        rows: i64,
        bytes: i64,
        err: &mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_cpg_xid_state(xid: u32) -> c_int;
    pub fn sift_cpg_tomb_find_seg(
        snap: *const sift_pg_base::abi::engine::CSiftDirSnapshot,
    ) -> *const crate::host::types::agg::SiftSegEntry;
    pub fn sift_cpg_tomb_append(
        rel: &HostRel,
        log: &mut sift_abi::handles::SiftTombLog,
        key: u64,
        xid: u32,
        cid: u32,
        kind: u8,
        flags: u16,
        val: u32,
        err: &mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_cpg_tomb_set_chan(
        rel: &HostRel,
        log: &mut sift_abi::handles::SiftTombLog,
        ch: &sift_abi::handles::SiftTombChan,
        err: &mut SiftErrBuf,
    ) -> SiftStatus;
}
pub use crate::pg::externs::{sift_host_buffile_read_exact, sift_host_buffile_write};
pub type Rows<'a> = sift_pg_base::pg::borrow::PgRef<'a, sift_pg_base::sys::pg::ReturnSetInfo>;
pub fn rel_must_exist(oid: u32) -> Result<u32, SiftError> {
    // SAFETY: `oid` is a plain PostgreSQL OID.
    sift_pg_base::guard::host_out(0u32, |o, eb| unsafe { sift_cpg_rel_must_exist(oid, o, eb) })
}
pub fn srf_put(rsi: Rows<'_>, vals: &[usize], nulls: &[bool]) -> Result<(), SiftError> {
    // SAFETY: `Rows` borrows a live `ReturnSetInfo` for the duration of the SQL call.
    sift_cpg_srf_put(unsafe { &*rsi.as_ptr() }, vals, nulls)
}
/// # Safety
/// The call returns a set and no result is materialized for it yet.
pub fn init_srf(fcinfo: &HostCallInfo) -> Result<Rows<'_>, SiftError> {
    // SAFETY: the caller upholds the contract, and a `&HostCallInfo` is the running call.
    let rsi = guard(|| unsafe {
        pg_server::InitMaterializedSRF(fcinfo.as_ptr(), 0);
        pg_sys::pg_fcinfo_resultinfo(fcinfo.as_ptr().cast())
    })?;
    // SAFETY: the result information lives as long as the call.
    unsafe { Rows::from_raw(rsi.cast()) }.ok_or_else(|| SiftError::invalid("missing result set"))
}
