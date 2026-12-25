//! Live C-ABI cutover for `src/col/f1/store_ops_zone.c`.

use crate::guard::host_try;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::pg::TEXTOID;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::f1_dict::SiftColValueC;
use crate::ffi_guard;
use crate::flip2_f1::src_zone::SiftSrcPruneC;
use crate::flip2_f1::store_card::SiftSrcLayoutC;
use crate::r3_f1_ws_ffi::abi::{
    BT_EQUAL_STRATEGY, COL_STRAT_JSONB_EXISTS, COL_STRAT_JSONB_TYPE, SCV_CODE, SCV_I32, SCV_I64,
    SIFT_F1_MAX_TYPE_TESTS, SIFT_SRC_JT_ALL, SIFT_SRC_JT_NONE, SIFT_STAR_MAX_DIMS,
    SIFT_STAR_MAX_KEYS, SK_ISNULL, SK_SEARCHARRAY, SSP_RANGE_LIST, SiftF1ScanC, SiftF1TypeTestC,
    SiftStarPushC, r3_a_collation_is_det_try, r3_a_deconstruct_text_array_try,
    r3_a_f1_idx_reader_ptr, r3_a_jsonb_key_leaf_try, r3_a_list_nth, r3_a_rd_layout_try,
    r3_a_rel_oid, r3_a_shape_qual_try, r3_a_star_attr_pushes_try, r3_a_text_datum_cstring_try,
    r3_a_text_datum_slice_try, r3_a_zone_bind_quals, r3_a_zone_compile_quals_try,
    r3_a_zone_fold_run_try, r3_a_zone_scan_arms_try, r3_a_zone_scankey_quals_try,
    r3_a_zone_table_quals,
};
use crate::r3_f1_ws_ffi::abi_src::{ScanKeyDataC, SiftAggSpecC};
use crate::r3_f1_ws_ffi::store_ops::sift_f1_att_leaf;
use crate::r3_f1_ws_ffi::{invariant_err, pg_alloc};

/// Direct infallible C-ABI export of `sift_f1_spec_scan`.
///
/// # Safety
/// `spec` must be valid; `scan` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_spec_scan(
    scan: *const SiftF1ScanC,
    spec: *const c_void,
) -> SiftF1ScanC {
    // SAFETY: zero-init or copy `scan`.
    let mut out: SiftF1ScanC = if scan.is_null() {
        // SAFETY: C-ABI pointer/struct invariants upheld by caller and host bridge.
        unsafe { core::mem::zeroed() }
    } else {
        // SAFETY: C-ABI pointer/struct invariants upheld by caller and host bridge.
        unsafe { *scan }
    };
    // SAFETY: `spec` points to a valid `SiftAggSpec`.
    unsafe {
        let sp = &*(spec as *const SiftAggSpecC);
        out.tid_range = sp.tid_range;
        out.tid_lo = sp.tid_lo;
        out.tid_hi = sp.tid_hi;
    }
    out
}

/// Direct infallible C-ABI export for `SiftZoneOps.quals_keys`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_f1_zone_quals_keys(
    _q: *const c_void,
    _keys: *mut *mut c_void,
    _nkeys: *mut c_int,
) -> bool {
    false
}

/// Direct infallible C-ABI export for `SiftDictOps.has_dict32`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_f1_dict_has_dict32(_relid: u32, _is_table: bool, _att: c_int) -> bool {
    false
}

/// Direct infallible C-ABI export for `SiftZoneOps.bind_quals`.
///
/// # Safety
/// `q` and `econtext` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_zone_bind_quals(
    _heap: *mut c_void,
    q: *mut c_void,
    econtext: *mut c_void,
) {
    // SAFETY: copies `econtext->ecxt_estate` into `q->estate`.
    unsafe { r3_a_zone_bind_quals(q, econtext) };
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_zone_compile_quals(
    heap: *mut c_void,
    indexqual: *mut c_void,
    _jsonqual: *mut c_void,
    cx: *mut HostMemCtx,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates qual compilation via `SIFT_HOST_TRY`.
    unsafe {
        crate::guard::run_host_try(err, |eb| {
            r3_a_zone_compile_quals_try(heap, indexqual, cx, out, eb)
        })
    }
}

unsafe fn str_key(
    lay: *const SiftSrcLayoutC,
    k: &ScanKeyDataC,
    out: &mut SiftSrcPruneC,
) -> Result<bool, SiftError> {
    let (sk_flags, sk_attno, sk_strategy, sk_subtype, sk_collation, sk_arg) = (
        k.sk_flags,
        k.sk_attno,
        k.sk_strategy,
        k.sk_subtype,
        k.sk_collation,
        k.sk_argument,
    );
    // SAFETY: `lay` is valid.
    let l = unsafe { sift_f1_att_leaf(lay, c_int::from(sk_attno)) };
    if l.is_null() {
        return Ok(false);
    }
    // SAFETY: `l` is non-null.
    let lr = unsafe { &*l };
    if lr.vtype != SCV_CODE
        || lr.wide
        || lr.lossy
        || lr.astext
        || lr.parent >= 0
        || !lr.path.is_null()
        || sk_strategy != BT_EQUAL_STRATEGY
        || sk_subtype != TEXTOID
        || (sk_flags & SK_ISNULL) != 0
        || sk_collation == 0
    {
        return Ok(false);
    }
    let mut is_det = false;
    crate::guard::host_try(|eb| {
        // SAFETY: checks collation determinism via `SIFT_HOST_TRY`.
        unsafe { r3_a_collation_is_det_try(sk_collation, &mut is_det, eb) }
    })?;
    if !is_det {
        return Ok(false);
    }
    let mut one = sk_arg;
    let mut vals: *mut usize = &mut one;
    let mut nulls: *mut bool = ptr::null_mut();
    let mut n: c_int = 1;
    if (sk_flags & SK_SEARCHARRAY) != 0 {
        // SAFETY: deconstructs text[] datum via `SIFT_HOST_TRY`.
        // SAFETY: C-ABI pointer/struct invariants upheld by caller and host bridge.
        host_try(|eb| unsafe {
            r3_a_deconstruct_text_array_try(sk_arg, &mut vals, &mut nulls, &mut n, eb)
        })?;
    }
    // SAFETY: allocates in CurrentMemoryContext.
    let strs = unsafe {
        pg_alloc(
            ptr::null_mut(),
            (n.max(1) as usize) * size_of::<SiftColValueC>(),
            8,
            true,
        )?
    } as *mut SiftColValueC;
    // SAFETY: zero-init `out`.
    *out = unsafe { core::mem::zeroed() };
    out.leaf = lr.id;
    out.strs = strs;
    for i in 0..(n.max(0) as usize) {
        // SAFETY: `nulls` is null or holds `n` entries.
        if !nulls.is_null() && unsafe { *nulls.add(i) } {
            continue;
        }
        let mut sptr: *const c_char = ptr::null();
        let mut slen: u32 = 0;
        crate::guard::host_try(|eb| {
            // SAFETY: `vals[i]` is a valid text datum.
            unsafe { r3_a_text_datum_slice_try(*vals.add(i), &mut sptr, &mut slen, eb) }
        })?;
        let idx = out.nvals as usize;
        // SAFETY: `idx < n`.
        unsafe {
            let slot = &mut *strs.add(idx);
            slot.v = sptr as usize;
            slot.len = slen;
        }
        out.nvals += 1;
    }
    Ok(out.nvals > 0)
}

pub(crate) unsafe fn f1_key_scan_impl(
    index: *mut c_void,
    keys: *const c_void,
    nkeys: c_int,
    spec: *const c_void,
) -> Result<SiftF1ScanC, SiftError> {
    let nprune: c_int = if spec.is_null() {
        0
    } else {
        // SAFETY: `spec` points to a valid `SiftAggSpec`.
        unsafe { (*(spec as *const SiftAggSpecC)).vqual_prune_n }
    };
    let cap = (nkeys.max(0) as usize)
        + (nprune.max(0) as usize)
        + SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS
        + 1;
    // SAFETY: allocates in CurrentMemoryContext.
    let prunes = unsafe { pg_alloc(ptr::null_mut(), cap * size_of::<SiftSrcPruneC>(), 8, true)? }
        as *mut SiftSrcPruneC;
    // SAFETY: zero-init `SiftF1ScanC`.
    let mut scan: SiftF1ScanC = unsafe { core::mem::zeroed() };
    scan.prunes = prunes;

    let mut lay: *const SiftSrcLayoutC = ptr::null();
    crate::guard::host_try(|eb| {
        // SAFETY: fetches layout for `index`.
        unsafe { r3_a_rd_layout_try(r3_a_f1_idx_reader_ptr(), index, &mut lay, eb) }
    })?;
    // SAFETY: `index` is valid.
    let indexoid = unsafe { r3_a_rel_oid(index) };

    let key_arr = keys as *const ScanKeyDataC;
    for i in 0..(nkeys.max(0) as usize) {
        // SAFETY: `keys` has `nkeys` `ScanKeyData` entries.
        let k = unsafe { &*key_arr.add(i) };
        let (sk_attno, sk_strategy, sk_arg) = (k.sk_attno, k.sk_strategy, k.sk_argument);
        if sk_strategy != COL_STRAT_JSONB_TYPE && sk_strategy != COL_STRAT_JSONB_EXISTS {
            // SAFETY: `scan.prunes[scan.nprunes]` is within `cap`.
            if unsafe { str_key(lay, k, &mut *scan.prunes.add(scan.nprunes as usize))? } {
                scan.nprunes += 1;
            }
            continue;
        }
        if (scan.ntypes as usize) >= SIFT_F1_MAX_TYPE_TESTS {
            return Err(invariant_err(format!(
                "an aggregate scan of index {indexoid} tests the JSON types of more than {SIFT_F1_MAX_TYPE_TESTS} keys"
            )));
        }
        if sk_strategy == COL_STRAT_JSONB_TYPE {
            let arg = sk_arg as i64;
            scan.types[scan.ntypes as usize] = SiftF1TypeTestC {
                leaf: (arg >> 16) as c_int,
                types: ((arg & 0xFFFF) as u32) >> 1,
                key: false,
                rootless: false,
            };
        } else {
            let mut name: *mut c_char = ptr::null_mut();
            crate::guard::host_try(|eb| {
                // SAFETY: converts text datum to cstring via `SIFT_HOST_TRY`.
                unsafe { r3_a_text_datum_cstring_try(sk_arg, &mut name, eb) }
            })?;
            let mut leaf: c_int = -1;
            // SAFETY: queries `f1_jsonb_ops.key_leaf` via `SIFT_HOST_TRY`.
            host_try(|eb| unsafe {
                r3_a_jsonb_key_leaf_try(indexoid, sk_attno, name, &mut leaf, eb)
            })?;
            scan.types[scan.ntypes as usize] = SiftF1TypeTestC {
                leaf,
                types: SIFT_SRC_JT_ALL & !SIFT_SRC_JT_NONE,
                key: true,
                rootless: false,
            };
        }
        scan.ntypes += 1;
    }

    if nprune > 0 {
        // SAFETY: `spec` is non-null when `nprune > 0`.
        let vqual = unsafe { (*(spec as *const SiftAggSpecC)).vqual as *const c_void };
        for i in 0..nprune {
            // SAFETY: `vqual` has at least `nprune` elements.
            let q = unsafe { r3_a_list_nth(vqual, i) };
            let mut ok = false;
            crate::guard::host_try(|eb| {
                // SAFETY: `scan.prunes[scan.nprunes]` is within `cap`.
                unsafe {
                    r3_a_shape_qual_try(
                        index,
                        lay,
                        q,
                        scan.prunes.add(scan.nprunes as usize),
                        &mut ok,
                        eb,
                    )
                }
            })?;
            if ok {
                scan.nprunes += 1;
            }
        }
    }
    Ok(scan)
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_key_scan(
    index: *mut c_void,
    keys: *const c_void,
    nkeys: c_int,
    spec: *const c_void,
    out: *mut SiftF1ScanC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid pointers.
        let s = unsafe { f1_key_scan_impl(index, keys, nkeys, spec)? };
        // SAFETY: `out` is valid.
        unsafe { *out = s };
        Ok(())
    })
}

pub(crate) unsafe fn f1_star_prunes_impl(
    index: *mut c_void,
    star: *const c_void,
    scan: &mut SiftF1ScanC,
) -> Result<(), SiftError> {
    if index.is_null() || star.is_null() {
        return Ok(());
    }
    const MAX_PUSH: usize = SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS;
    let mut att: [c_int; MAX_PUSH] = [0; MAX_PUSH];
    // SAFETY: zero-init `SiftStarPushC` array.
    let mut push: [SiftStarPushC; MAX_PUSH] = unsafe { core::mem::zeroed() };
    let mut np: c_int = 0;
    // SAFETY: queries star attr pushes via `SIFT_HOST_TRY`.
    // SAFETY: C-ABI pointer/struct invariants upheld by caller and host bridge.
    host_try(|eb| unsafe {
        r3_a_star_attr_pushes_try(star, att.as_mut_ptr(), push.as_mut_ptr(), &mut np, eb)
    })?;
    if np == 0 {
        return Ok(());
    }
    let mut lay: *const SiftSrcLayoutC = ptr::null();
    crate::guard::host_try(|eb| {
        // SAFETY: fetches layout for `index`.
        unsafe { r3_a_rd_layout_try(r3_a_f1_idx_reader_ptr(), index, &mut lay, eb) }
    })?;
    for i in 0..(np as usize) {
        let l = if att[i] > 0 {
            // SAFETY: `lay` is valid.
            unsafe { sift_f1_att_leaf(lay, att[i]) }
        } else {
            ptr::null()
        };
        if l.is_null() {
            continue;
        }
        // SAFETY: `l` is non-null.
        let lr = unsafe { &*l };
        if lr.wide || (lr.vtype != SCV_I32 && lr.vtype != SCV_I64) || push[i].kind != SSP_RANGE_LIST
        {
            continue;
        }
        let nr = push[i].nranges.max(0) as usize;
        // SAFETY: allocates in CurrentMemoryContext.
        let kids = unsafe {
            pg_alloc(
                ptr::null_mut(),
                nr.max(1) * size_of::<SiftSrcPruneC>(),
                8,
                true,
            )?
        } as *mut SiftSrcPruneC;
        for j in 0..nr {
            // SAFETY: `push[i].ranges[j]` and `kids[j]` are valid.
            unsafe {
                let r = &*push[i].ranges.add(j);
                (*kids.add(j)).leaf = lr.id;
                (*kids.add(j)).lo = r.lo;
                (*kids.add(j)).hi = r.hi;
            }
        }
        // SAFETY: `scan.prunes[scan.nprunes]` has room per `f1_key_scan_impl`.
        unsafe {
            *scan.prunes.add(scan.nprunes as usize) = SiftSrcPruneC {
                leaf: 0,
                lo: 0,
                hi: 0,
                nvals: 0,
                vals: ptr::null(),
                any: true,
                nkids: push[i].nranges,
                kids,
                nulltest: 0,
                strs: ptr::null_mut(),
            };
        }
        scan.nprunes += 1;
    }
    Ok(())
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_star_prunes(
    index: *mut c_void,
    star: *const c_void,
    scan: *mut SiftF1ScanC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid pointers.
        unsafe { f1_star_prunes_impl(index, star, &mut *scan) }
    })
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f1_zone_scan_table(
    spec: *const c_void,
    g: *mut c_void,
    rel: *mut c_void,
    quals: *const c_void,
    snap: *mut c_void,
    nskip: c_int,
    stats: *mut c_void,
    star: *mut c_void,
    next_chunk: *const c_void,
    chunk_arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if nskip != 0 {
            // SAFETY: `rel` is valid.
            let relid = unsafe { r3_a_rel_oid(rel) };
            return Err(invariant_err(format!(
                "Format 1 has no device parts to leave out of the scan of table {relid}"
            )));
        }
        let mut clauses: *mut c_void = ptr::null_mut();
        let mut estate: *mut c_void = ptr::null_mut();
        // SAFETY: extracts table quals clauses and estate.
        unsafe { r3_a_zone_table_quals(quals, &mut clauses, &mut estate) };
        crate::guard::host_try(|eb| {
            // SAFETY: runs fold via `SIFT_HOST_TRY`.
            unsafe {
                r3_a_zone_fold_run_try(
                    spec,
                    g,
                    rel,
                    true,
                    clauses,
                    estate,
                    stats,
                    star,
                    snap,
                    ptr::null(),
                    next_chunk,
                    chunk_arg,
                    eb,
                )
            }
        })?;
        Ok(())
    })
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f1_zone_scan_run(
    spec: *const c_void,
    g: *mut c_void,
    index: *mut c_void,
    keys: *const c_void,
    nkeys: c_int,
    snap: *mut c_void,
    nskip: c_int,
    router: *const c_void,
    stats: *mut c_void,
    star: *mut c_void,
    next_chunk: *const c_void,
    chunk_arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if nskip != 0 || !router.is_null() {
            // SAFETY: `index` is valid.
            let relid = unsafe { r3_a_rel_oid(index) };
            return Err(invariant_err(format!(
                "Format 1 has no device parts or scope summaries to scan index {relid} by"
            )));
        }
        // SAFETY: builds scan keys and star prunes.
        let mut scan = unsafe { f1_key_scan_impl(index, keys, nkeys, spec)? };
        // SAFETY: adds star prunes.
        unsafe { f1_star_prunes_impl(index, star, &mut scan)? };
        let mut quals: *mut c_void = ptr::null_mut();
        crate::guard::host_try(|eb| {
            // SAFETY: builds scankey quals via `SIFT_HOST_TRY`.
            unsafe { r3_a_zone_scankey_quals_try(index, keys, nkeys, &mut quals, eb) }
        })?;
        crate::guard::host_try(|eb| {
            // SAFETY: runs fold via `SIFT_HOST_TRY`.
            unsafe {
                r3_a_zone_fold_run_try(
                    spec,
                    g,
                    index,
                    false,
                    quals,
                    ptr::null_mut(),
                    stats,
                    star,
                    snap,
                    &scan,
                    next_chunk,
                    chunk_arg,
                    eb,
                )
            }
        })?;
        Ok(())
    })
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f1_zone_scan_arms(
    cohort: *mut c_void,
    arms: *const c_void,
    heap: *mut c_void,
    index: *mut c_void,
    keys: *const c_void,
    nkeys: c_int,
    snap: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: zero-init or compute key scan.
        let scan: SiftF1ScanC = if !index.is_null() {
            // SAFETY: C-ABI pointer/struct invariants upheld by caller and host bridge.
            unsafe { f1_key_scan_impl(index, keys, nkeys, ptr::null())? }
        } else {
            // SAFETY: C-ABI pointer/struct invariants upheld by caller and host bridge.
            unsafe { core::mem::zeroed() }
        };
        crate::guard::host_try(|eb| {
            // SAFETY: delegates arms fold via `SIFT_HOST_TRY`.
            unsafe {
                r3_a_zone_scan_arms_try(cohort, arms, heap, index, keys, nkeys, snap, &scan, eb)
            }
        })?;
        Ok(())
    })
}
