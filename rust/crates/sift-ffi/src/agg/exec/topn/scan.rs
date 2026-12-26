//! Thin FFI bridges for `src/agg/topn/tbl_src.c` backed by `#![forbid(unsafe_code)]`
//! `sift_agg_exec::topn_scan`.

use core::ffi::{c_int, c_void};
use core::slice;
use sift_abi::pg::FLOAT8OID;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_agg_exec::topn_scan::{
    TopnColData, TopnColView, VEC_I32, datum_order_i64, scan_table_batch,
};

use crate::agg::exec::abi::vec::CSiftVec;
use crate::agg::exec::common::opt_slice;

type OfferRowFn = unsafe extern "C" fn(
    *mut c_void,
    u64,
    *const i64,
    u8,
    *mut bool,
    *mut SiftErrBuf,
) -> SiftStatus;
type ReadThetaFn = unsafe extern "C" fn(*mut c_void, *mut i64, *mut bool) -> bool;

/// Converts a raw PG `Datum` into an order-preserving `i64` (`datum_order_i64`).
pub(crate) fn sift_rs_topn_datum_order_i64(d: u64, typid: u32) -> i64 {
    datum_order_i64(d, typid)
}

/// Scans one Top-N table batch with leading-key theta pruning (`tbl_scan` inner loop).
///
/// # Safety
/// All pointers must cover their declared lengths (`n`, `nkeys`).
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_topn_tbl_scan_batch(
    n: u32,
    mask: *const u64,
    tags: *const u64,
    nkeys: c_int,
    key_vecs: *const *const CSiftVec,
    key_typids: *const u32,
    desc0: bool,
    nulls_first0: bool,
    allow_tie: bool,
    cb_ctx: *mut c_void,
    offer_fn: OfferRowFn,
    theta_fn: ReadThetaFn,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let nu = n as usize;
    let nku = nkeys.max(0) as usize;
    if nu == 0 || nku == 0 {
        return SiftStatus::Ok;
    }
    let nwords = nu.div_ceil(64);
    // SAFETY: caller guarantees valid slices for batch of `nu` rows and `nku` keys.
    let (mask_s, tag_s, kv_ptrs, ktyps) = unsafe {
        (
            (!mask.is_null()).then(|| slice::from_raw_parts(mask, nwords)),
            slice::from_raw_parts(tags, nu),
            slice::from_raw_parts(key_vecs, nku),
            opt_slice(key_typids, nku),
        )
    };
    let mut cols: Vec<TopnColView<'_>> = Vec::with_capacity(nku);
    // SAFETY: each `kv_ptrs[k]` points to a valid `CSiftVec` with `nu` elements.
    unsafe {
        for k in 0..nku {
            let v = &*kv_ptrs[k];
            let valid = (!v.valid.is_null()).then(|| slice::from_raw_parts(v.valid, nwords));
            let data = if ktyps[k] == FLOAT8OID {
                TopnColData::F64(slice::from_raw_parts(v.data.cast::<f64>(), nu))
            } else if v.r#type == VEC_I32 {
                TopnColData::I32(slice::from_raw_parts(v.data.cast::<i32>(), nu))
            } else {
                TopnColData::I64(slice::from_raw_parts(v.data.cast::<i64>(), nu))
            };
            cols.push(TopnColView {
                all_valid: v.all_valid,
                valid,
                data,
            });
        }
    }
    let (mut th_val, mut th_null) = (0i64, false);
    // SAFETY: invokes non-throwing `sift_tourn_theta` wrapper.
    let has_th = unsafe { theta_fn(cb_ctx, &mut th_val, &mut th_null) };
    let res = scan_table_batch(
        nu,
        mask_s,
        tag_s,
        &cols,
        desc0,
        nulls_first0,
        allow_tie,
        has_th,
        th_val,
        th_null,
        |tid, keys, nulls| {
            let mut accepted = false;
            // SAFETY: invokes `SIFT_HOST_TRY`-wrapped C `sift_tourn_offer` trampoline.
            let st = unsafe { offer_fn(cb_ctx, tid, keys.as_ptr(), nulls, &mut accepted, err) };
            if st.is_ok() { Ok(accepted) } else { Err(st) }
        },
        || {
            let (mut tv, mut tn) = (0i64, false);
            // SAFETY: invokes non-throwing `sift_tourn_theta` wrapper.
            let ht = unsafe { theta_fn(cb_ctx, &mut tv, &mut tn) };
            (ht, tv, tn)
        },
    );
    match res {
        Ok(()) => SiftStatus::Ok,
        Err(st) => st,
    }
}
