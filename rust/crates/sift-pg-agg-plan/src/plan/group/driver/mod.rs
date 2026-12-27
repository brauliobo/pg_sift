//! Thin C-ABI shim and orchestration driver for `src/agg/group/group.c`, backed by
//! `#![forbid(unsafe_code)]` `sift_agg_vexpr::{agg_root, group_ops}`.
//!
//! All PostgreSQL-throwing calls go through the C host switch (`SIFT_HOST_TRY` in
//! `src/agg/group/group.c`) so zero `siglongjmp` unwinds ever cross a Rust stack frame.

#[cfg(feature = "host-pg")]
pub mod batch;
#[cfg(feature = "host-pg")]
pub mod fold;
#[cfg(feature = "host-pg")]
pub mod lifecycle;

use crate::plan::group::driver::batch::{
    grouped_slots_inner, presize_set_inner, update_slice_inner,
};
use crate::plan::group::driver::fold::fold_row_inner;

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_agg_vexpr::group_ops::{
    Acc, FoldErr, SAGG_COUNT, SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR, acc_combine, agg_nan_op_index,
    classify_acc_op, is_ext_call, is_gen_kind, spec_count_only, wide_slice_cap,
};
use sift_host::SiftError;
use sift_simd::agg::hash1;

use crate::guard::{opt_slice, opt_slice_mut};
use crate::hooks::sift_rs_group_ext_merge;
use sift_abi::pg::PG_MAX_ALLOC_SIZE;
use sift_pg_agg_abi::acc::CAggAcc;
use sift_pg_agg_abi::agg::{CSiftAggCall, CSiftAggSpec};
use sift_pg_agg_abi::group::{CAggSet, CSiftAggGroup, SiftAggDistPutFn};
use sift_pg_agg_abi::vector::{CSiftBatchSel, CSiftVec};

pub use sift_pg_agg_exec::consts::SIFT_PACK_MAX_KEYS;

/// C-ABI argument block for the C host switch (`SIFT_HOST_TRY` in `src/agg/group/group.c`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CGrpArgs {
    pub g: *mut CSiftAggGroup,
    pub set: *mut CAggSet,
    pub ptr_a: *mut c_void,
    pub ptr_b: *mut c_void,
    pub ptr_c: *mut c_void,
    pub ptr_d: *mut c_void,
    pub u64_a: u64,
    pub u64_b: u64,
    pub u32_a: u32,
    pub u32_b: u32,
    pub i32_a: c_int,
    pub flag_a: bool,
    pub flag_b: bool,
}

impl Default for CGrpArgs {
    fn default() -> Self {
        Self {
            g: ptr::null_mut(),
            set: ptr::null_mut(),
            ptr_a: ptr::null_mut(),
            ptr_b: ptr::null_mut(),
            ptr_c: ptr::null_mut(),
            ptr_d: ptr::null_mut(),
            u64_a: 0,
            u64_b: 0,
            u32_a: 0,
            u32_b: 0,
            i32_a: 0,
            flag_a: false,
            flag_b: false,
        }
    }
}

pub const GOP_FLOAT_OVERFLOW: u32 = 1;
pub const GOP_WIDE_OVERFLOW: u32 = 2;
pub const GOP_GEN_PLAIN: u32 = 6;
pub const GOP_GEN_COMBINE: u32 = 7;
pub const GOP_GEN_RESET_TMP: u32 = 8;
pub const GOP_GID_FOLD_SLICE: u32 = 11;
pub const GOP_COMPACT_BATCH: u32 = 12;
pub const GOP_GENKEYS_APPLY: u32 = 17;
pub const GOP_UPDATE_GENKEYS_LOOP: u32 = 18;
pub const GOP_HBYTES_PUT_STR: u32 = 19;
pub const GOP_CODE_UPSERT_SLOT: u32 = 20;
pub const GOP_CODE_GROW: u32 = 21;
pub const GOP_HT_RESERVE_BATCH: u32 = 22;
pub const GOP_HT_UPSERT_BATCH: u32 = 23;
pub const GOP_STR_BATCH_UPSERT: u32 = 24;
pub const GOP_WIDE_UPSERT: u32 = 25;
pub const GOP_HT_PRESIZE: u32 = 27;
pub const GOP_SCAN_SINK: u32 = 28;
pub const GOP_NEW_GROUP: u32 = 29;
pub const GOP_SET_INIT_ALLOC: u32 = 30;
pub const GOP_FINISH_C_PARTS: u32 = 31;
pub const GOP_HELD_ANY_OVERFLOW: u32 = 32;
pub const GOP_RAISE_OVERFLOW: u32 = 33;
pub const GOP_BULK_NEXT: u32 = 34;
pub const GOP_TABLES_NEXT_STEP: u32 = 35;
pub const GOP_FREE_HOST: u32 = 36;
pub const GOP_HASH_MEM_LIMIT: u32 = 37;
pub const GOP_NEW_TAIL: u32 = 38;

use crate::plan::group::node::grp_host;

#[inline]
pub fn host_op(op: u32, a: &mut CGrpArgs) -> Result<(), SiftError> {
    grp_host(op, a)
}

#[inline]
pub fn to_acc(a: &CAggAcc) -> Acc {
    Acc {
        n: a.n,
        v0: a.v0,
        v1: a.v1,
        aux: a.aux,
    }
}

#[inline]
pub fn write_acc(dst: &mut CAggAcc, src: Acc) {
    dst.n = src.n;
    dst.v0 = src.v0;
    dst.v1 = src.v1;
    dst.aux = src.aux;
}

#[inline]
pub fn exact_float() -> bool {
    // SAFETY: reading immutable-during-query PG GUC global.
    sift_pg_agg_abi::core_misc::sift_agg_exact_float.load(core::sync::atomic::Ordering::Relaxed)
}

#[inline]
pub fn nan_mask(op_idx: usize) -> u8 {
    sift_pg_agg_abi::sys_root_nan_fold::sift_nan_next[op_idx & 3]
        .load(core::sync::atomic::Ordering::Relaxed)
}

#[inline]
pub fn raise_fold_err(e: FoldErr) -> Result<(), SiftError> {
    let mut a = CGrpArgs::default();
    match e {
        FoldErr::FloatOverflow => host_op(GOP_FLOAT_OVERFLOW, &mut a),
        FoldErr::WideOverflow => host_op(GOP_WIDE_OVERFLOW, &mut a),
    }
}

// ============================================================================
// Direct non-throwing C-ABI exports
// ============================================================================

/// Returns `true` if `spec` is a plain unfiltered `COUNT(*)` (`sift_agg_spec_count_only`).
///
/// # Safety
/// `spec` must be a valid `SiftAggSpec` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_spec_count_only(spec: *const CSiftAggSpec) -> bool {
    // SAFETY: `spec` is null-checked before reading.
    let Some(s) = (unsafe { spec.as_ref() }) else {
        return false;
    };
    let naggs = s.naggs.max(0) as usize;
    // SAFETY: `s.agg` covers `naggs` readable calls.
    let calls = unsafe { opt_slice(s.agg, naggs) };
    let pairs: Vec<(u32, i32)> = calls.iter().map(|c| (c.kind, c.fclause)).collect();
    spec_count_only(s.nkeys, s.nsets, s.nbins, s.nfilters, &pairs)
}

/// Adds `n` rows directly to plain `COUNT(*)` accumulators (`sift_agg_group_add_rows`).
///
/// # Safety
/// `g` must be a valid `SiftAggGroup` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_group_add_rows(g: *mut CSiftAggGroup, n: u64) {
    // SAFETY: `g` is null-checked; `set[0].plain` covers `spec.naggs`.
    let Some(grp) = (unsafe { g.as_mut() }) else {
        return;
    };
    // SAFETY: caller upholds C-ABI pointer and bounds invariants.
    let (spec, set0) = unsafe { (&*grp.spec, &mut *grp.set) };
    let naggs = spec.naggs.max(0) as usize;
    // SAFETY: caller upholds C-ABI pointer and bounds invariants.
    let plain = unsafe { opt_slice_mut(set0.plain, naggs) };
    for acc in plain {
        acc.n += n as i64;
    }
    if spec.constant_groups && n > 0 {
        set0.plain_row = true;
    }
}

/// Computes the group hash of a key in `set` (`group_group_hash`).
///
/// # Safety
/// `set` is valid; `key` covers `klen` readable bytes (or 16 for packed, 8 for int64).
pub unsafe extern "C" fn group_group_hash(
    set: *const CAggSet,
    key: *const c_void,
    klen: u32,
    nulls: u64,
) -> u64 {
    // SAFETY: `set` and `key` satisfy caller invariants.
    let Some(st) = (unsafe { set.as_ref() }) else {
        return 0;
    };
    if st.wide {
        // SAFETY: `sift_aggk_hash_bytes` reads `klen` bytes from `key`.
        return hash1(unsafe { crate::hooks::sift_aggk_hash_bytes(key, klen) } ^ nulls);
    }
    if st.packed {
        // SAFETY: `key` covers 16 readable bytes (`SiftInlineKey16`).
        let bytes = unsafe { opt_slice(key.cast::<u8>(), 16) };
        let u0 = u64::from_ne_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]);
        let u1 = u64::from_ne_bytes([
            bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15],
        ]);
        return hash1(u0 ^ hash1(u1));
    }
    // SAFETY: `key` covers 8 readable bytes (`int64`).
    let bytes = unsafe { opt_slice(key.cast::<u8>(), 8) };
    let x = i64::from_ne_bytes([
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
    ]);
    hash1(x as u64)
}

// ============================================================================
// `ffi_guard!`-protected `SIFT_RS_CALL` drivers
// ============================================================================

pub unsafe fn group_fold_row_run(
    g: *mut CSiftAggGroup,
    a: *const CSiftAggCall,
    acc: *mut CAggAcc,
    v: *const CSiftVec,
    v2: *const CSiftVec,
    r: u16,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer invariants.
    unsafe { fold_row_inner(g, a, acc, v, v2, r) }
}

pub unsafe fn group_append_key_str_run(
    g: *mut CSiftAggGroup,
    p: *const c_char,
    len: u32,
) -> Result<(), SiftError> {
    let mut ha = CGrpArgs {
        g,
        ptr_a: p.cast_mut().cast(),
        u32_a: len,
        ..CGrpArgs::default()
    };
    host_op(GOP_HBYTES_PUT_STR, &mut ha)
}

pub unsafe fn group_grouped_slots_run(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    n: u16,
    keyvec: *const *const CSiftVec,
) -> Result<*const u64, SiftError> {
    // SAFETY: caller upholds C-ABI pointer and bounds invariants.
    unsafe { grouped_slots_inner(g, set, n, keyvec.cast::<*mut CSiftVec>()) }
}

pub unsafe fn group_update_slice_run(
    g: *mut CSiftAggGroup,
    only: c_int,
    bs: *const CSiftBatchSel,
    keyvec: *const *const CSiftVec,
    argvec: *const *const CSiftVec,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer and bounds invariants.
    unsafe {
        update_slice_inner(
            g,
            only,
            bs,
            keyvec.cast::<*mut CSiftVec>(),
            argvec.cast::<*mut CSiftVec>(),
        )
    }
}

pub unsafe fn group_update_set_run(
    g: *mut CSiftAggGroup,
    only: c_int,
    bs: *const CSiftBatchSel,
    keyvec: *const *const CSiftVec,
    argvec: *const *const CSiftVec,
) -> Result<(), SiftError> {
    // SAFETY: `g` and `bs` are valid.
    let (grp, bsel) = unsafe { (&*g, &*bs) };
    if bsel.n_active == 0 {
        return Ok(());
    }
    if grp.gkeys.is_null() || bsel.n_active == 1 {
        // SAFETY: caller upholds C-ABI pointer and bounds invariants.
        return unsafe { group_update_slice_run(g, only, bs, keyvec, argvec) };
    }
    let cap = wide_slice_cap(grp.budget, grp.dist_budget, PG_MAX_ALLOC_SIZE as u64);
    let mut ha = CGrpArgs {
        g,
        ptr_a: bs.cast_mut().cast(),
        ptr_b: keyvec.cast_mut().cast(),
        ptr_c: argvec.cast_mut().cast(),
        u64_a: cap,
        i32_a: only,
        ..CGrpArgs::default()
    };
    host_op(GOP_UPDATE_GENKEYS_LOOP, &mut ha)
}

pub unsafe fn group_merge_acc_run(
    g: *mut CSiftAggGroup,
    a: *const CSiftAggCall,
    d: *mut CAggAcc,
    s: *const CAggAcc,
) -> Result<(), SiftError> {
    // SAFETY: pointers are valid.
    let (call, dst_c, src_c) = unsafe { (&*a, &mut *d, &*s) };
    match call.kind {
        SAGG_COUNT | SAGG_COUNT_STAR => {
            dst_c.n += src_c.n;
            dst_c.aux += src_c.aux;
            return Ok(());
        }
        SAGG_COUNT_DISTINCT => {
            dst_c.v0 = dst_c.v0.wrapping_add(src_c.v0);
            dst_c.aux |= src_c.aux;
            return Ok(());
        }
        _ => {}
    }
    if is_gen_kind(call.kind) {
        let mut ha = CGrpArgs {
            g,
            ptr_a: a.cast_mut().cast(),
            ptr_b: d.cast(),
            ptr_c: s.cast_mut().cast(),
            ..CGrpArgs::default()
        };
        return host_op(GOP_GEN_COMBINE, &mut ha);
    }
    if is_ext_call(call.kind, call.arg.typid) {
        return unsafe {
            // SAFETY: delegates directly to `sift_rs_group_ext_merge`.
            sift_pg_base::host_result!(sift_rs_group_ext_merge(g.cast(), a.cast(), d, s))
        };
    }
    let op = classify_acc_op(call.kind, call.arg.typid, call.arg.derive, exact_float());
    let nmask = nan_mask(agg_nan_op_index(call.kind, call.arg.typid));
    let mut dv = to_acc(dst_c);
    let sv = to_acc(src_c);
    if let Err(e) = acc_combine(op, nmask, &mut dv, &sv) {
        raise_fold_err(e)?;
    }
    write_acc(dst_c, dv);
    Ok(())
}

pub unsafe fn group_presize_set_run(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer invariants.
    unsafe { presize_set_inner(g, set) }
}

pub unsafe fn group_scan_sink_run(
    g: *mut CSiftAggGroup,
    put: SiftAggDistPutFn,
    arg: *mut c_void,
) -> Result<(), SiftError> {
    // SAFETY: `g` is valid.
    let grp = unsafe { &mut *g };
    grp.dist_put = Some(put);
    grp.dist_arg = arg;
    for s in 0..(grp.nsets.max(0) as usize) {
        // SAFETY: `s < grp.nsets`.
        unsafe { (*grp.set.add(s)).cmp_off = true };
    }
    grp.dist_budget = 0;
    let mut ha = CGrpArgs {
        g,
        ..CGrpArgs::default()
    };
    host_op(GOP_SCAN_SINK, &mut ha)
}

pub unsafe fn sift_rs_group_fold_row(
    g: *mut CSiftAggGroup,
    a: *const CSiftAggCall,
    acc: *mut CAggAcc,
    v: *const CSiftVec,
    v2: *const CSiftVec,
    r: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    {
        let _f = || {
            // SAFETY: caller upholds C-ABI pointer invariants.
            unsafe { group_fold_row_run(g, a, acc, v, v2, r) }
        };
        unsafe { sift_pg_base::guard::run_ffi(err, _f) }
    }
}

pub unsafe fn sift_rs_group_append_key_str(
    g: *mut CSiftAggGroup,
    p: *const c_char,
    len: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    {
        let _f = || {
            // SAFETY: caller upholds C-ABI pointer invariants.
            unsafe { group_append_key_str_run(g, p, len) }
        };
        unsafe { sift_pg_base::guard::run_ffi(err, _f) }
    }
}

pub unsafe fn sift_rs_group_update_set(
    g: *mut CSiftAggGroup,
    only: c_int,
    bs: *const CSiftBatchSel,
    keyvec: *const *mut CSiftVec,
    argvec: *const *mut CSiftVec,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    {
        let _f = || {
            // SAFETY: caller upholds C-ABI pointer invariants.
            unsafe { group_update_set_run(g, only, bs, keyvec.cast(), argvec.cast()) }
        };
        unsafe { sift_pg_base::guard::run_ffi(err, _f) }
    }
}

pub unsafe fn sift_rs_group_merge_acc(
    g: *mut CSiftAggGroup,
    a: *const CSiftAggCall,
    d: *mut CAggAcc,
    s: *const CAggAcc,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    {
        let _f = || {
            // SAFETY: caller upholds C-ABI pointer invariants.
            unsafe { group_merge_acc_run(g, a, d, s) }
        };
        unsafe { sift_pg_base::guard::run_ffi(err, _f) }
    }
}
