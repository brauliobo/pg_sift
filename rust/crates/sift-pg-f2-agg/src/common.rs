use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::handles::SiftAggParScan;
pub use sift_abi::pg::PG_MAX_ALLOC_SIZE;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
pub(crate) use sift_f2_agg::pred_ext::fnv1a_64;
use sift_pg_base::c::{sift_host_alloc, sift_host_free, sift_host_realloc};
pub(crate) use sift_pg_base::guard::opt_slice as slice_from_raw_opt;
pub(crate) use sift_pg_base::guard::opt_slice_mut as slice_from_raw_mut_opt;
#[inline]
pub(crate) unsafe fn host_alloc_in(cx: *mut HostMemCtx, bytes: usize, align: usize, zero: bool) -> *mut u8 {
    let mut eb = SiftErrBuf::default();
    unsafe { sift_host_alloc(cx, ptr::null_mut(), bytes.max(1), align, zero, &mut eb) }
}
#[inline]
pub(crate) unsafe fn host_realloc_ptr(ptr_arg: *mut u8, new_bytes: usize) -> *mut u8 {
    let mut eb = SiftErrBuf::default();
    unsafe { sift_host_realloc(ptr_arg, ptr::null_mut(), new_bytes.max(1), &mut eb) }
}
#[inline]
pub(crate) unsafe fn host_free_ptr<T>(p: *mut T) {
    if !p.is_null() {
        unsafe { sift_host_free(p) };
    }
}
pub(crate) use sift_pg_f2_scope::preagg::distinct::fmix64;
#[inline]
pub(crate) fn pg_f8_cmp(a: f64, b: f64) -> i32 {
    if a.is_nan() {
        return if b.is_nan() { 0 } else { 1 };
    }
    if b.is_nan() {
        return -1;
    }
    if a < b {
        -1
    } else if a > b {
        1
    } else {
        0
    }
}
#[inline]
pub(crate) unsafe fn host_alloc_typed<T>(cx: *mut HostMemCtx, n: usize, align: usize, zero: bool) -> *mut T {
    unsafe { host_alloc_in(cx, n * core::mem::size_of::<T>(), align, zero) }.cast::<T>()
}
#[inline]
pub(crate) unsafe fn make_sift_vec(
    data: *mut u8,
    valid: *mut u64,
    len: u16,
    all_valid: bool,
    dense: bool,
    r#type: u32,
    dict: *const c_void,
) -> sift_pg_agg_exec::CSiftVec {
    // SAFETY: caller provides backing buffers valid for `len` lanes of `r#type`.
    unsafe {
        sift_pg_agg_exec::CSiftVec::from_parts(sift_pg_agg_exec::CSiftVecParts {
            data: data.cast(),
            valid,
            sel: ptr::null_mut(),
            len,
            all_valid,
            dense,
            r#type,
            scale: 0,
            nan: ptr::null(),
            dict,
            typid: 0,
            typlen: 0,
            typbyval: false,
        })
        .unwrap_or_else(|_| sift_pg_agg_exec::CSiftVec::empty_typed(r#type))
    }
}
pub(crate) unsafe fn ensure_u32_buf(pcx: *mut HostMemCtx, buf: *mut *mut u32, cap: *mut u32, need: u32) -> bool {
    unsafe {
        let cur_cap = *cap;
        if need <= cur_cap {
            return true;
        }
        let bytes = (need as usize) * core::mem::size_of::<u32>();
        let old_ptr = *buf;
        let new_ptr = if old_ptr.is_null() {
            host_alloc_in(pcx, bytes, 4, false)
        } else {
            host_realloc_ptr(old_ptr.cast(), bytes)
        }
        .cast::<u32>();
        if new_ptr.is_null() {
            return false;
        }
        *buf = new_ptr;
        *cap = need;
        true
    }
}
#[inline]
pub(crate) const fn preagg_trunc_stride(kind: u8) -> i64 {
    sift_f2_agg::preagg::source_rank::preagg_trunc_stride(kind)
}
#[inline]
pub(crate) fn dict_lookup_str(dict: &sift_pg_agg_exec::CSiftGranuleDict, key: i64) -> Option<(*const c_char, u32)> {
    if key < 0 || (key as u64) >= u64::from(dict.n) || dict.off.is_null() || dict.bytes.is_null() {
        return None;
    }
    let code = key as usize;
    unsafe {
        let off = *dict.off.add(code);
        let end = *dict.off.add(code + 1);
        Some((dict.bytes.add(off as usize), end - off))
    }
}
pub(crate) use sift_pg_base::pg::externs::{RecoveryInProgress, bms_is_subset};
sift_pg_base::pg_extern! {
    pub(crate) fn sift_f2_agg_strip_relabel_node(e: *const sift_abi::PgNode) -> *const sift_abi::PgNode;
    pub(crate) fn sift_f2e_pg_pdel_idx_has(px: *const sift_abi::HostPendingIndex, tid: u64) -> bool;
    pub(crate) fn two_preagg_batch_flush(arg: *mut c_void);
    pub(crate) fn two_preagg_close_stored(ctx: *mut sift_abi::handles::TwoPreaggCtx);
    pub(crate) fn two_preagg_open_stored(ctx: *mut sift_abi::handles::TwoPreaggCtx);
    pub(crate) fn two_preagg_try_granule(arg: *mut c_void, o: *const crate::preagg::elem_month::CSiftF2GranOffer) -> bool;
}
pub(crate) use sift_pg_base::pg::externs::{TransactionIdDidCommit, get_rel_relkind, pfree};
pub(crate) use sift_pg_base::pg::externs::{bms_is_member, sift_f2agg_mcxt_create};
pub(crate) use sift_pg_col::am::tramps_b::sift_col_index_stale;
#[inline]
pub(crate) fn call_eb<T>(f: impl FnOnce(*mut SiftErrBuf) -> T) -> Result<T, sift_host::SiftError> {
    let mut out = None;
    sift_pg_base::pg::error::pg_try(|eb| {
        out = Some(f(eb as *mut SiftErrBuf));
        err_status(eb)
    })?;
    out.ok_or_else(|| sift_host::SiftError::invariant("call_eb completed without output"))
}
#[inline]
pub(crate) fn closed<T>(
    body: Result<T, sift_host::SiftError>,
    close: Result<(), sift_host::SiftError>,
) -> Result<T, sift_host::SiftError> {
    let value = body?;
    close?;
    Ok(value)
}
#[inline]
pub(crate) unsafe fn result_to_status(err: *mut SiftErrBuf, res: Result<(), sift_host::SiftError>) -> SiftStatus {
    match res {
        Ok(()) => SiftStatus::Ok,
        Err(e) => unsafe { sift_pg_base::guard::write_error(err, &e) },
    }
}
#[inline]
pub(crate) fn err_status(err: *const SiftErrBuf) -> SiftStatus {
    if err.is_null() {
        return SiftStatus::Ok;
    }
    SiftStatus::from_u32(unsafe { (*err).status })
}
#[inline]
pub(crate) fn err_failed(err: *const SiftErrBuf) -> bool {
    !err_status(err).is_ok()
}
#[inline]
pub(crate) unsafe fn write_out<T>(out: *mut T, err: *const SiftErrBuf, val: T) {
    if !err_failed(err) && !out.is_null() {
        unsafe { *out = val };
    }
}
#[inline]
pub(crate) unsafe fn finish_out<T>(out: *mut T, err: *const SiftErrBuf, val: T) -> SiftStatus {
    let st = err_status(err);
    if st.is_ok() && !out.is_null() {
        unsafe { *out = val };
    }
    st
}
/// C-ABI mirror of `SiftProjVisIn` shared across F2 projection modules.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(crate) struct CSiftProjVisIn {
    pub(crate) inserts_settled: bool,
    pub(crate) has_dv: bool,
    pub(crate) dv_settled: bool,
    pub(crate) heap_host: bool,
    pub(crate) sort_kind: bool,
    pub(crate) has_envelope: bool,
    pub(crate) dirty_vm: bool,
}
pub(crate) use sift_pg_agg_plan::plan::pb::refuse::sift_agg_arms_noted;
pub(crate) use sift_pg_agg_plan::plan::qual::exports::sift_agg_json_text_unambiguous;
pub(crate) use sift_pg_agg_plan::plan::s1::exports::sift_agg_pgexpr_exec;
pub(crate) use sift_pg_f2_storage::storage::root::stor::proj::sift_derived_proj_orderable;
#[inline]
pub(crate) unsafe fn sift_agg_key_generic(spec: *const c_void, col: *const c_void) -> bool {
    unsafe { sift_pg_agg_plan::plan::node::datum::sift_agg_key_generic(spec.cast(), col.cast()) }
}
#[inline]
pub(crate) unsafe fn sift_agg_par_end(par: *mut SiftAggParScan) {
    unsafe { sift_pg_agg_exec::compat::agg_pwt_ffi::par_threads_run::sift_agg_par_end(par.cast()) }
}
pub(crate) use sift_pg_base::pg::externs::MemoryContextReset;
#[inline]
pub(crate) unsafe fn or_err<T>(err: *mut SiftErrBuf, res: Result<T, sift_host::SiftError>, default: T) -> T {
    match res {
        Ok(v) => v,
        Err(e) => {
            let _ = unsafe { crate::guard::run_ffi(err, || Err(e)) };
            default
        }
    }
}
#[inline]
pub(crate) const fn host_arg<T, U>(value: *const T) -> *mut U {
    value.cast::<U>().cast_mut()
}

use sift_abi::col::{SIFT_COL_CMP_GE, SIFT_COL_CMP_LE};
use sift_pg_f2_storage::storage::l0::zone_verdict::{SiftColPred, SiftColValue};

pub(crate) struct DateBounds {
    slots: [*mut SiftColPred; 2],
    saved: [SiftColPred; 2],
    values: [*mut SiftColValue; 2],
}

impl DateBounds {
    pub(crate) unsafe fn install(preds: *mut SiftColPred, indices: [i32; 2], values: [*mut SiftColValue; 2]) -> Self {
        unsafe {
            let slots = indices.map(|idx| preds.add(idx as usize));
            let saved = slots.map(|slot| *slot);
            for ((slot, value), op) in slots.into_iter().zip(values).zip([SIFT_COL_CMP_GE, SIFT_COL_CMP_LE]) {
                let pred = &mut *slot;
                pred.op = op;
                pred.vals = value;
            }
            Self { slots, saved, values }
        }
    }

    pub(crate) fn set(&mut self, lo: i32, hi: i32) {
        for (value, bound) in self.values.into_iter().zip([lo, hi]) {
            unsafe { (*value).v.i = i64::from(bound) };
        }
    }
}

impl Drop for DateBounds {
    fn drop(&mut self) {
        for (slot, pred) in self.slots.into_iter().zip(self.saved) {
            unsafe { slot.write(pred) };
        }
    }
}
