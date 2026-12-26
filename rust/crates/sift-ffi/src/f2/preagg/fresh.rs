//! `ffi_guard!`-protected C-ABI exports backing `src/col/f2/preagg/am.c`
//! (`sift-f2-preagg::freshness`) and the dimension keys of `delta.c`.

use core::ffi::c_int;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_preagg::delta_exec::normalize_dim_values;
use sift_f2_preagg::freshness::{
    PackedDv, PartState, RecordSource, check_packed_dv, record_reusable,
};
use sift_f2_preagg::wire::DimKind;

use crate::ffi_guard;
use crate::guard::{opt_slice, opt_slice_mut};

/// Whether a derived record can be carried over for its source part.
///
/// # Safety
/// `out` and `err` are valid.
pub unsafe extern "C" fn sift_rs_preagg_record_reusable(
    flags: u32,
    src_dv_gen: u64,
    src_ndead: u32,
    has_dv: bool,
    dv_settled: bool,
    dv_gen: u64,
    ndead: u32,
    patched: bool,
    global: bool,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let rec = RecordSource {
            flags,
            src_gen: 0,
            src_dv_gen,
            src_ndead,
        };
        let part = PartState {
            has_dv,
            dv_settled,
            dv_gen,
            ndead,
            patched,
        };
        // SAFETY: `out` is writable per the caller contract.
        unsafe { *out = record_reusable(rec, part, global) };
        Ok(())
    })
}

/// Verdict on a packed deletion vector: 0 absent, 1 present, 2 stored though
/// unsettled, 3 invalid header.
///
/// # Safety
/// `sec` is null or covers `len` readable bytes; `verdict` and `err` are valid.
pub unsafe extern "C" fn sift_rs_preagg_packed_dv_check(
    flags: u32,
    src_gen: u64,
    src_dv_gen: u64,
    src_ndead: u32,
    is_slice: bool,
    sec: *const u8,
    len: u64,
    ngranules: u32,
    rows: u64,
    verdict: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let rec = RecordSource {
            flags,
            src_gen,
            src_dv_gen,
            src_ndead,
        };
        // SAFETY: a non-null `sec` covers `len` bytes and `verdict` is writable.
        unsafe {
            let bytes = (!sec.is_null()).then(|| opt_slice(sec, len as usize));
            *verdict = match check_packed_dv(rec, is_slice, bytes, ngranules, rows) {
                PackedDv::Absent => 0,
                PackedDv::Present => 1,
                PackedDv::UnsettledStored => 2,
                PackedDv::InvalidHeader => 3,
            };
        }
        Ok(())
    })
}

/// Rewrites the raw values of one dimension column into cube keys.
///
/// # Safety
/// `vals` and `nulls` cover `n` entries; `ok` and `err` are valid.
pub unsafe extern "C" fn sift_rs_preagg_normalize_dim(
    kind: u8,
    vals: *mut i64,
    nulls: *mut bool,
    n: u32,
    ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: both columns hold `n` entries and `ok` is writable.
        unsafe {
            let vals = opt_slice_mut(vals, n as usize);
            let nulls = opt_slice_mut(nulls, n as usize);
            *ok = DimKind::from_u8(kind).is_none_or(|k| normalize_dim_values(k, vals, nulls));
        }
        Ok(())
    })
}
