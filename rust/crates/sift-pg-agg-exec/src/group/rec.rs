//! Live C-ABI exports for `src/agg/group/int.h`, replacing `src/agg/group/rec.c` (352 LOC).
//!
//! Pure Rust bulk record buffer (`RsAggBulk`), `SiftAggAccIn -> CAggAcc` conversion,
//! and record-state slot upsert via `flip5_agg_exec::ht` and `ht_twolevel`.

use crate::abi::misc::sift_agg_exact_float;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_agg_exec::par::threads_pack::fsum_of_double as safe_fsum_of_double;

use crate::abi::vec::{CSiftTwoLevelHT, PG_MAX_ALLOC_SIZE};

use crate::abi::agg::CAggAcc;
use crate::abi::agg::CSiftAggGroup;
use crate::abi::spec::CSiftAggCall;
use crate::common::agg_class_of_oid;
use crate::consts::{
    SAGG_AVG, SAGG_AVG_DISTINCT, SAGG_C_F64, SAGG_C_I32, SAGG_C_I64, SAGG_SUM, SAGG_SUM_DISTINCT,
};

use crate::group::dist_tiered::sift_ht_ext_ptr;

/// C-ABI mirror of `SiftAggStrIn` (`src/agg/gpu/scan.h`, size 16).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggStrIn {
    pub p: *const u8,
    pub len: u32,
}

/// C-ABI mirror of `SiftAggAccIn` (`src/agg/gpu/scan.h`, size 48).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggAccIn {
    pub n: i64,
    pub v0: u64,
    pub v1: i64,
    pub str_ptr: *const u8,
    pub len: u32,
    pub fsum: bool,
    pub _pad: [u8; 3],
    pub aux: i64,
}

/// Pure Rust bulk record buffer (`AggBulk`), stored directly in `g->bulk`.
#[derive(Debug)]
pub struct RsAggBulk {
    pub open: bool,
    pub n: usize,
    pub cap: usize,
    pub at: usize,
    pub nkeys: usize,
    pub naggs: usize,
    pub key: Vec<i64>,
    pub nulls: Vec<u64>,
    pub acc: Vec<CAggAcc>,
}

#[inline]
pub fn fsum_of_double(sum: f64, count: i64) -> CAggAcc {
    let (n, v0, v1, aux) = safe_fsum_of_double(sum, count);
    CAggAcc { n, v0, v1, aux }
}

/// Converts a `SiftAggAccIn` into `AggAcc` (`sift_rs_group_acc_of_in`).
///
/// # Safety
/// `a_raw`, `in_raw`, and `out` must be valid pointers.
pub unsafe extern "C" fn sift_rs_group_acc_of_in(
    a_raw: *const c_void,
    in_raw: *const CSiftAggAccIn,
    out: *mut CAggAcc,
) {
    // SAFETY: `a_raw` and `in_raw` are valid.
    let (a, inp) = unsafe { (&*a_raw.cast::<CSiftAggCall>(), &*in_raw) };
    let mut acc = CAggAcc {
        n: inp.n,
        v0: inp.v0,
        v1: inp.v1,
        aux: if inp.fsum { inp.aux } else { 0 },
    };
    let kind = a.kind;
    let typid = a.arg.typid;
    // SAFETY: reads `sift_agg_exact_float`.
    let exact_f = sift_agg_exact_float.load(core::sync::atomic::Ordering::Relaxed);
    let is_fsum_op = !exact_f
        && agg_class_of_oid(typid) == SAGG_C_F64
        && matches!(
            kind,
            SAGG_SUM | SAGG_AVG | SAGG_SUM_DISTINCT | SAGG_AVG_DISTINCT
        );
    if !inp.fsum && is_fsum_op {
        acc = fsum_of_double(f64::from_bits(inp.v0), inp.n);
    }
    // SAFETY: `out` is writable.
    unsafe { *out = acc };
}

pub(crate) unsafe fn group_rec_state(
    g: *mut CSiftAggGroup,
    key: *const i64,
    strings: *const CSiftAggStrIn,
    nulls: u64,
) -> Result<*mut u8, sift_host::SiftError> {
    use crate::spill::group::{group_slot_of, prepare_inline_key};
    unsafe {
        let set = (*g).set;
        if (*set).nk == 0 {
            return Ok((*set).plain.cast());
        }
        let tl = (*set).tlht.cast::<CSiftTwoLevelHT>();
        if tl.is_null() {
            let ht = &raw mut (*set).ht;
            let slot = group_slot_of(g, set, ht, key, strings.cast(), nulls)?;
            return Ok(sift_ht_ext_ptr(ht, slot));
        }
        prepare_inline_key(g, set, key, nulls);
        crate::hash::twolevel::upsert_batch(
            &mut *tl,
            (*g).hash.as_ptr(),
            (*g).ikey.as_ptr().cast(),
            1,
            (*g).slots.as_mut_ptr(),
        )?;
        let slot = (*g).slots[0];
        let ht = if (*tl).two_level {
            &(*tl).buckets[((*slot).hash64 >> 56) as usize]
        } else {
            &(*tl).single
        };
        Ok(sift_ht_ext_ptr(ht, slot))
    }
}

#[inline]
fn bulk_bytes_calc(nkeys: usize, naggs: usize, n: u64) -> u64 {
    n.saturating_mul(
        (nkeys * size_of::<i64>() + size_of::<u64>() + naggs * size_of::<CAggAcc>()) as u64,
    )
}

/// Begins bulk record mode when eligible (`sift_agg_group_bulk_begin`).
///
/// # Safety
/// `g_raw` must be a valid `SiftAggGroup *`.
pub unsafe fn sift_agg_group_bulk_begin(g_raw: *mut c_void, records: u64) -> bool {
    // SAFETY: caller guarantees `g_raw`, `g->spec`, and `g->set[0]` are valid.
    let (g, spec, set0_nk) = unsafe {
        let g = &mut *g_raw.cast::<CSiftAggGroup>();
        let spec = &*g.spec;
        let set0_nk = (*g.set).nk;
        (g, spec, set0_nk)
    };
    let nkeys = spec.nkeys;
    let naggs = spec.naggs;

    if !g.bulk.is_null()
        || spec.nsets != 0
        || set0_nk != nkeys
        || nkeys == 0
        || spec.topk != 0
        || !g.gkeys.is_null()
        || g.ndist != 0
        || g.nfilters != 0
        || !g.r#gen.is_null()
        || bulk_bytes_calc(nkeys as usize, naggs as usize, records)
            > g.budget.min(PG_MAX_ALLOC_SIZE as u64)
    {
        return false;
    }
    for k in 0..(nkeys as usize) {
        // SAFETY: `spec.key` covers `nkeys` entries.
        let cls = agg_class_of_oid(unsafe { (*spec.key.add(k)).typid });
        if cls != SAGG_C_I32 && cls != SAGG_C_I64 {
            return false;
        }
    }
    let cap = (records as usize).max(1);
    let b = Box::new(RsAggBulk {
        open: true,
        n: 0,
        cap: records as usize,
        at: 0,
        nkeys: nkeys as usize,
        naggs: naggs as usize,
        key: vec![0i64; cap * (nkeys as usize)],
        nulls: vec![0u64; cap],
        acc: vec![CAggAcc::default(); cap * (naggs as usize)],
    });
    g.bulk = Box::into_raw(b).cast();
    true
}

/// Closes bulk record ingestion (`sift_agg_group_bulk_end`).
///
/// # Safety
/// `g_raw` must be a valid `SiftAggGroup *`.
pub unsafe fn sift_agg_group_bulk_end(g_raw: *mut c_void) {
    // SAFETY: `g_raw` points to a valid `SiftAggGroup`.
    let b = unsafe { (*g_raw.cast::<CSiftAggGroup>()).bulk.cast::<RsAggBulk>() };
    if !b.is_null() {
        // SAFETY: `b` is valid.
        unsafe { (*b).open = false };
    }
}

/// Returns bytes accounted to `g->bulk` (`group_bulk_bytes`).
///
/// # Safety
/// `g_raw` must be a valid `SiftAggGroup *`.
pub unsafe extern "C" fn group_bulk_bytes(g_raw: *const c_void) -> u64 {
    // SAFETY: `g_raw` points to a valid `SiftAggGroup`.
    let b = unsafe { (*g_raw.cast::<CSiftAggGroup>()).bulk.cast::<RsAggBulk>() };
    if b.is_null() {
        0
    } else {
        // SAFETY: `b` is valid.
        let br = unsafe { &*b };
        bulk_bytes_calc(br.nkeys, br.naggs, br.cap as u64)
    }
}

/// Frees `g->bulk` (`group_bulk_free`).
///
/// # Safety
/// `g_raw` must be a valid `SiftAggGroup *`.
pub unsafe extern "C" fn group_bulk_free(g_raw: *mut c_void) {
    // SAFETY: `g_raw` points to a valid `SiftAggGroup`.
    let g = unsafe { &mut *g_raw.cast::<CSiftAggGroup>() };
    let b = g.bulk.cast::<RsAggBulk>();
    if !b.is_null() {
        // SAFETY: `b` was created via `Box::into_raw`.
        drop(unsafe { Box::from_raw(b) });
        g.bulk = ptr::null_mut();
    }
}

/// Reserves one record slot in `g->bulk` if open, copying `key` and `nulls` and returning
/// writable `CAggAcc *` for C to merge (`sift_rs_group_bulk_alloc_slot`).
///
/// # Safety
/// `g_raw` and `key` must be valid pointers.
pub unsafe extern "C" fn sift_rs_group_bulk_alloc_slot(
    g_raw: *mut c_void,
    key: *const i64,
    key_nulls: u64,
) -> *mut CAggAcc {
    // SAFETY: `g_raw` points to a valid `SiftAggGroup`.
    let b_ptr = unsafe { (*g_raw.cast::<CSiftAggGroup>()).bulk.cast::<RsAggBulk>() };
    if b_ptr.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `b_ptr` is valid.
    let b = unsafe { &mut *b_ptr };
    if !b.open {
        return ptr::null_mut();
    }
    let idx = b.n;
    let kbase = idx * b.nkeys;
    // SAFETY: `key` covers `b.nkeys`.
    let kslice = unsafe { slice::from_raw_parts(key, b.nkeys) };
    b.key[kbase..kbase + b.nkeys].copy_from_slice(kslice);
    b.nulls[idx] = key_nulls;
    let abase = idx * b.naggs;
    for slot in &mut b.acc[abase..abase + b.naggs] {
        *slot = CAggAcc::default();
    }
    b.n += 1;
    // SAFETY: `abase < b.acc.len()`.
    unsafe { b.acc.as_mut_ptr().add(abase) }
}

/// Checks whether `group_bulk_settle` needs to flush `g->bulk` into set 0 (`sift_rs_group_bulk_needs_flush`).
///
/// # Safety
/// `g_raw` must be a valid `SiftAggGroup *`.
pub unsafe extern "C" fn sift_rs_group_bulk_needs_flush(g_raw: *const c_void) -> bool {
    // SAFETY: caller guarantees `g_raw` and `g->set[0]` are valid.
    let g = unsafe { &*g_raw.cast::<CSiftAggGroup>() };
    if g.bulk.is_null() {
        return false;
    }
    // SAFETY: `g.set` points to set 0.
    let set0 = unsafe { &*g.set };
    let cnt = if !set0.tlht.is_null() {
        // SAFETY: `set0.tlht` is non-null and valid.
        unsafe { (*set0.tlht.cast::<CSiftTwoLevelHT>()).count }
    } else {
        u64::from(set0.ht.count)
    };
    let cmp_cnt = if set0.cmp.is_null() {
        0
    } else {
        // SAFETY: `set0.cmp` is non-null and valid.
        unsafe { (*set0.cmp).count }
    };
    cnt != 0 || cmp_cnt != 0 || g.spilled
}

/// Returns count and slice pointers of `g->bulk` for iteration/flush (`sift_rs_group_bulk_view`).
///
/// # Safety
/// `g_raw` and non-null outputs must be valid pointers.
pub unsafe extern "C" fn sift_rs_group_bulk_view(
    g_raw: *const c_void,
    key_out: *mut *const i64,
    nulls_out: *mut *const u64,
    acc_out: *mut *const CAggAcc,
) -> u64 {
    // SAFETY: `g_raw` points to a valid `SiftAggGroup`.
    let b_ptr = unsafe { (*g_raw.cast::<CSiftAggGroup>()).bulk.cast::<RsAggBulk>() };
    if b_ptr.is_null() {
        return 0;
    }
    // SAFETY: `b_ptr` is valid.
    let b = unsafe { &*b_ptr };
    // SAFETY: outputs are writable when non-null.
    unsafe {
        if !key_out.is_null() {
            *key_out = b.key.as_ptr();
        }
        if !nulls_out.is_null() {
            *nulls_out = b.nulls.as_ptr();
        }
        if !acc_out.is_null() {
            *acc_out = b.acc.as_ptr();
        }
    }
    b.n as u64
}

/// Advances the `g->bulk` emit cursor by one record (`sift_rs_group_bulk_pop`).
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_rs_group_bulk_pop(
    g_raw: *mut c_void,
    key_out: *mut *const i64,
    nulls_out: *mut u64,
    acc_out: *mut *const CAggAcc,
) -> bool {
    // SAFETY: `g_raw` points to a valid `SiftAggGroup`.
    let b_ptr = unsafe { (*g_raw.cast::<CSiftAggGroup>()).bulk.cast::<RsAggBulk>() };
    if b_ptr.is_null() {
        return false;
    }
    // SAFETY: `b_ptr` is valid.
    let b = unsafe { &mut *b_ptr };
    if b.at == b.n {
        return false;
    }
    let idx = b.at;
    b.at += 1;
    // SAFETY: `idx < b.n`, outputs are writable.
    unsafe {
        *key_out = b.key.as_ptr().add(idx * b.nkeys);
        *nulls_out = b.nulls[idx];
        *acc_out = b.acc.as_ptr().add(idx * b.naggs);
    }
    true
}
