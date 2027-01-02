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
    // SAFETY: the caller upholds the contract; `text_to_cstring` returns a NUL-terminated C string.
    unsafe { Ok(cstring_lossy(cstr_bytes(guard(|| sys::text_to_cstring(datum as *const _))?))) }
}

pub fn sift_cpg_get_attname(relid: u32, att: i16) -> Result<CString, SiftError> {
    // SAFETY: raises for a column that does not exist; returns a NUL-terminated C string.
    unsafe { Ok(cstring_lossy(cstr_bytes(guard(|| sys::get_attname(relid, att, false))?))) }
}

#[inline]
pub fn text_datum_bytes(bytes: &[u8]) -> Result<usize, SiftError> {
    crate::leaves::safe::text_datum_bytes(bytes)
}

#[cfg(feature = "testing")]
mod col_test_inval_export {
    use super::HostRel;
    #[sift_pg_base::pg::pg_entry(export, abi = "C", entry = sift_col_test_inval)]
    pub fn export(idx: Option<&HostRel>) -> Result<(), sift_pg_base::pg::PgError> {
        if let Some(idx) = idx {
            super::sift_col_test_inval(idx);
        }
        Ok(())
    }
}

#[cfg(feature = "testing")]
pub fn sift_col_test_inval(idx: &HostRel) {
    unsafe extern "C" {
        static sift_test_col_rel_inval: bool;
        fn sift_col_rel_poison(rel: *mut c_void);
    }
    // SAFETY: test-only relcache invalidation hook; `idx` is a live open `Relation`.
    unsafe {
        if !sift_test_col_rel_inval {
            return;
        }
        let rel = idx.as_ptr().cast::<sys::RelationData>();
        if (*rel).rd_refcnt == 0 {
            return;
        }
        let col_rel = crate::am::index_api::sift_col_rel(idx.as_ptr());
        if !col_rel.is_null() {
            sift_col_rel_poison(col_rel.cast());
        }
        let opts = (*rel).rd_options;
        if !opts.is_null() {
            let hdr = opts.cast::<u32>().read_unaligned();
            let sz = (hdr >> 2) as usize;
            sys::pfree(opts.cast());
            (*rel).rd_options = core::ptr::null_mut();
            const MCXT_ALLOC_NO_OOM: c_int = 0x02;
            let poison = sift_pg_base::pg::externs::MemoryContextAllocExtended(
                sift_pg_base::pg::externs::CacheMemoryContext,
                sz,
                MCXT_ALLOC_NO_OOM,
            );
            if !poison.is_null() {
                sift_pg_base::guard::opt_slice_mut(poison.cast::<u8>(), sz).fill(0x7f);
            }
        }
        sys::RelationCacheInvalidateEntry((*rel).rd_id);
    }
}
pub use sift_pg_base::pg::mcxt::{mcxt_current as sift_cpg_mcxt_current, mcxt_switch as sift_cpg_mcxt_switch};

unsafe extern "C" {
    pub fn sift_cpg_mem_assert(tag: *const c_char, cx: &HostMemCtx, budget: usize, err: &mut SiftErrBuf) -> SiftStatus;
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
    pub fn sift_cpg_rel_must_exist(oid: u32, out: &mut u32, err: &mut SiftErrBuf) -> SiftStatus;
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
    pub fn sift_cpg_wt_expect(wt: *mut c_void, bytes: u64);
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
    pub fn sift_mem_allocset_create(parent: *mut HostMemCtx, name: *const c_char) -> *mut HostMemCtx;
    pub fn sift_entry_pg_report(
        elevel: i32,
        code: i32,
        msg: *mut u8,
        hint: *mut u8,
        detail: *mut u8,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_mem_budget_bytes(kind: c_int, npart: c_int, div: c_int) -> usize;
    pub fn sift_wt_begin(index: &HostRel, mode: c_int) -> *mut sift_abi::HostWriteTarget;
    pub fn sift_wt_finish(wt: *mut sift_abi::HostWriteTarget);
}

sift_pg_base::pg_try_status_fns! {
    pub sift_cpg_col_open_index(oid: u32, mode: c_int, out: *mut *mut HostRel) => *out = crate::host::f1::sift_col_open_index(oid, mode);
    pub sift_cpg_tomb_append(rel: &HostRel, log: &mut sift_abi::handles::SiftTombLog, key: u64, xid: u32, cid: u32, kind: u8, flags: u16, val: u32) => crate::host::f1::sift_tomb_append(rel, log, key, xid, cid, kind, flags, val);
    pub sift_cpg_tomb_set_chan(rel: &HostRel, log: &mut sift_abi::handles::SiftTombLog, ch: &sift_abi::handles::SiftTombChan) => crate::host::f1::sift_tomb_set_chan(rel, log, ch);
    pub sift_cpg_mcxt_create(parent: Option<&HostMemCtx>, name: *const c_char, small: bool, out: *mut *mut HostMemCtx) => {
        let p = parent.map_or(pg_externs::CurrentMemoryContext, HostMemCtx::as_ptr);
        *out = if small { sys::AllocSetContextCreateInternal(p.cast(), name, sys::ALLOCSET_SMALL_MINSIZE as usize, sys::ALLOCSET_SMALL_INITSIZE as usize, sys::ALLOCSET_SMALL_MAXSIZE as usize).cast() } else { sift_mem_allocset_create(p, name) };
    };
    pub sift_cpg_mcxt_register_drop(cx: Option<&HostMemCtx>, ptr: *mut c_void, drop_fn: unsafe extern "C" fn(*mut c_void), slot_out: *mut *mut c_void) => {
        let slot = pg_server::sift_rs_own(cx.map_or(pg_externs::CurrentMemoryContext, HostMemCtx::as_ptr), ptr, drop_fn);
        if !slot_out.is_null() { *slot_out = slot; }
    };
    pub sift_cpg_tuple_form_datum(fcinfo: &HostCallInfo, vals: *const usize, nulls: *const bool, out: &mut usize) => *out = pg_server::sift_result_row(fcinfo.as_ptr(), vals.cast_mut().cast(), nulls.cast_mut()) as usize;
    pub sift_cpg_result_row(fcinfo: &HostCallInfo, vals: *const usize, nulls: *const bool, out: &mut usize) => *out = pg_server::sift_result_row(fcinfo.as_ptr(), vals.cast_mut().cast(), nulls.cast_mut()) as usize;
    pub sift_cpg_arg_i64_array(fcinfo: &HostCallInfo, i: c_int, vals_out: *mut *mut usize, nulls_out: *mut *mut bool, n_out: *mut c_int) => {
        let arr = sys::pg_detoast_datum(fcinfo.args().value::<i64>(i as usize) as *mut sys::varlena).cast::<sys::ArrayType>();
        sys::deconstruct_array(arr, sift_abi::pg::INT8OID, size_of::<i64>() as c_int, true, b'd' as c_char, vals_out.cast(), nulls_out, n_out);
    };
    pub sift_cpg_wt_begin(index: &HostRel, mode: c_int, out: *mut *mut c_void) => *out = sift_wt_begin(index, mode).cast();
    pub sift_cpg_wt_finish(wt: *mut c_void) => sift_wt_finish(wt.cast());
}

sift_pg_base::pg_plain_fns! {
    pub sift_cpg_ereport_msg(elevel: c_int, msg: *const c_char, detail: *const c_char, hint: *const c_char, err: &mut SiftErrBuf) -> SiftStatus => sift_entry_pg_report(elevel, 0, msg.cast_mut().cast(), hint.cast_mut().cast(), detail.cast_mut().cast(), err);
    pub sift_cpg_mcxt_disarm_drop(slot: *mut sift_abi::HostSlot) -> () => { if !slot.is_null() { slot.cast::<*mut u8>().write(core::ptr::null_mut()); } };
    pub sift_cpg_arg_tid(fcinfo: &HostCallInfo, i: c_int, blk: &mut u32, off: &mut u16) -> () => {
        let tid = *(fcinfo.args().value::<i64>(i as usize) as *const sift_abi::ffi::CItemPointerData);
        (*blk, *off) = (tid.block(), tid.ip_posid);
    };
    pub sift_cpg_mem_budget(kind: c_int, npart: c_int, div: c_int) -> usize => sift_mem_budget_bytes(kind, npart, div);
}
pub type Rows<'a> = sift_pg_base::pg::borrow::PgRef<'a, sift_pg_base::sys::pg::ReturnSetInfo>;
pub fn rel_must_exist(oid: u32) -> Result<u32, SiftError> {
    crate::leaves::safe::rel_must_exist(oid)
}
pub fn srf_put(rsi: Rows<'_>, vals: &[usize], nulls: &[bool]) -> Result<(), SiftError> {
    // SAFETY: `Rows` borrows a live `ReturnSetInfo` for the duration of the SQL call.
    sift_cpg_srf_put(unsafe { &*rsi.as_ptr() }, vals, nulls)
}
/// # Safety
/// The call returns a set and no result is materialized for it yet.
pub fn init_srf(fcinfo: &HostCallInfo) -> Result<Rows<'_>, SiftError> {
    // SAFETY: the caller upholds the contract; the result information lives as long as the call.
    unsafe {
        let rsi = guard(|| {
            pg_server::InitMaterializedSRF(fcinfo.as_ptr(), 0);
            pg_sys::pg_fcinfo_resultinfo(fcinfo.as_ptr().cast())
        })?;
        Rows::from_raw(rsi.cast()).ok_or_else(|| SiftError::invalid("missing result set"))
    }
}
