//! Live C-ABI cutover for `src/col/f1/scan/{point.c,scope.c}`.

use crate::guard::host_try;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::col::SIFT_COLD_ASTEXT;
use sift_abi::col::SIFT_COLD_LOSSY;
use sift_abi::col::SIFT_COLK_SCALAR;
use sift_abi::col::SIFT_COLT_DATE;
use sift_abi::col::SIFT_COLT_INT2;
use sift_abi::col::SIFT_COLT_INT4;
use sift_abi::col::SIFT_COLT_INT8;
use sift_abi::col::SIFT_COLT_TEXT;
use sift_abi::col::SIFT_COLT_TIMESTAMP;
use sift_abi::col::SIFT_COLT_TIMESTAMPTZ;
use sift_abi::col::SIFT_COLT_UUID;
use sift_abi::ffi::CItemPointerData;
use sift_abi::ffi::CSiftScopePair;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::am_table_ffi::col_api::SiftColDef;
use crate::ffi_guard;
use crate::flip2_f1::ctest::SiftColPredC;
use crate::r3_f1_bm_ffi::seg::SiftColSegmentC;
use crate::r3_f1_ws_ffi::abi::{
    SIFT_COLOP_EQ, SIFT_COLOP_IN, SiftColSelC, SiftColUnitC, col_nwords,
};
use crate::r3_f1_ws_ffi::abi_src::SiftColSourceC;
use crate::r3_f1_ws_ffi::scan::source::sift_col_sel_count;
use crate::r3_f1_ws_ffi::scan::{
    ColUnitC, SIFT_COLO_NOWBUF, SIFT_CUNIT_UNKNOWN, SIFT_CWBUF_LOOKUP_MAX, bit_set, bit_test,
    r3_c_cseg_dirty_try, r3_c_cseg_point_stream_next_try, r3_c_cseg_unit_of_sb,
    r3_c_cunit_find_rows_try, r3_c_rel_nblocks_try, r3_c_scope_columns_try, r3_c_scope_groups_try,
    r3_c_scope_key_pairs_try, r3_c_scope_members_try,
};
use crate::r3_f1_ws_ffi::wbuf::lookup::sift_rs_cwbuf_lookup;
use crate::r3_f1_ws_ffi::wbuf::{
    SIFT_SEG_WBUF_OPEN, SIFT_SEG_WBUF_SEALED, block_sb, key_block, r3_b_def_has_kinds,
};
use crate::r3_f1_ws_ffi::{err_from_buf, invariant_err, pg_alloc};

// ---- point.c ----

/// Direct C-ABI export of `scan_ptid_merge_runs`.
///
/// # Safety
/// `a` must point to `n` valid `SiftKey` (`u64`) elements.
pub unsafe extern "C" fn scan_ptid_merge_runs(a: *mut u64, n: u32) {
    let len = n as usize;
    if len <= 1 {
        return;
    }
    // SAFETY: `a` holds `len` `u64` elements.
    let slice = unsafe { core::slice::from_raw_parts_mut(a, len) };
    // Rust's `sort_unstable` / TimSort (`sort`) merges natural ascending runs in O(n log r) passes.
    slice.sort();
}

/// Direct infallible C-ABI export of `sift_col_point_tids`.
///
/// # Safety
/// `src` and `n` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_point_tids(src: *const c_void, n: *mut u32) -> *const u64 {
    // SAFETY: `src` points to a valid `SiftColSource` and `n` is valid.
    unsafe {
        let sp = &*(src as *const SiftColSourceC);
        *n = sp.nptid;
        sp.ptid
    }
}

/// Direct infallible C-ABI export of `sift_col_wbuf_lookup_ok`.
///
/// # Safety
/// `def` and `p` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_wbuf_lookup_ok(
    def: *const SiftColDef,
    p: *const SiftColPredC,
) -> bool {
    // SAFETY: `def` and `p` are valid.
    let (d, pr) = unsafe { (&*def, &*p) };
    if ((pr.op as u32) != SIFT_COLOP_EQ && (pr.op as u32) != SIFT_COLOP_IN)
        || pr.nvals < 1
        || pr.nvals > SIFT_CWBUF_LOOKUP_MAX
    {
        return false;
    }
    // SAFETY: pure leaf check.
    if d.parent >= 0
        || d.kind != SIFT_COLK_SCALAR
        || d.lanes != 0
        || d.lane != 0
        || (d.flags & (SIFT_COLD_LOSSY | SIFT_COLD_ASTEXT)) != 0
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `r3_b_def_has_kinds`.
        || unsafe { r3_b_def_has_kinds(def) }
    {
        return false;
    }
    matches!(
        d.col_type,
        SIFT_COLT_INT2
            | SIFT_COLT_INT4
            | SIFT_COLT_INT8
            | SIFT_COLT_DATE
            | SIFT_COLT_TIMESTAMP
            | SIFT_COLT_TIMESTAMPTZ
            | SIFT_COLT_TEXT
            | SIFT_COLT_UUID
    )
}

/// C-ABI FFI entrypoint for `sift_col_wbuf_lookup`.
///
/// # Safety
/// Caller must pass valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_wbuf_lookup(
    src: *mut c_void,
    p: *const SiftColPredC,
    mcxt: *mut HostMemCtx,
    n_out: *mut u32,
    out: *mut *mut CItemPointerData,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `n_out` and `out` are valid.
        unsafe {
            *n_out = 0;
            *out = ptr::null_mut();
        }
        let sp = src as *mut SiftColSourceC;
        // SAFETY: `sp` points to a valid `SiftColSource`.
        let (flags, index, heap, schema, src_mcxt, dir) = unsafe {
            (
                (*sp).flags,
                (*sp).index,
                (*sp).heap,
                (*sp).schema,
                (*sp).mcxt,
                (*sp).dir,
            )
        };
        if (flags & SIFT_COLO_NOWBUF) == 0 {
            return Ok(());
        }
        // SAFETY: `dir` points to a valid `SiftDirSnapshot`.
        let (nsegs, segs) = unsafe {
            let d = &*dir;
            (d.nsegs as usize, d.segs_ptr())
        };
        let mut all = Vec::<CItemPointerData>::new();
        let mut rows: u64 = 0;
        for i in 0..nsegs {
            // SAFETY: `i < nsegs`.
            let seg = unsafe { &*segs.add(i) };
            if seg.kind != SIFT_SEG_WBUF_OPEN && seg.kind != SIFT_SEG_WBUF_SEALED {
                continue;
            }
            let mut m = 0u32;
            let mut r = 0u64;
            let mut t: *mut CItemPointerData = ptr::null_mut();
            // SAFETY: invokes `sift_rs_cwbuf_lookup`.
            host_try(|eb| unsafe {
                sift_rs_cwbuf_lookup(index, seg, schema, p, src_mcxt, &mut m, &mut r, &mut t, eb)
            })?;
            rows += r;
            if m > 0 {
                // SAFETY: `t` holds `m` valid `CItemPointerData` entries.
                let sl = unsafe { core::slice::from_raw_parts(t, m as usize) };
                all.extend_from_slice(sl);
            }
        }
        if (all.len() as u64) * 4 > rows {
            // SAFETY: clears `SIFT_COLO_NOWBUF` on `sp`.
            unsafe { (*sp).flags = flags & !SIFT_COLO_NOWBUF };
            return Ok(());
        }
        if !all.is_empty() {
            let mut nblocks: u32 = 0;
            // SAFETY: queries heap relation blocks via `SIFT_HOST_TRY`.
            host_try(|eb| unsafe { r3_c_rel_nblocks_try(heap, &mut nblocks, eb) })?;
            all.retain(|tid| {
                let blk = (u32::from(tid.bi_hi) << 16) | u32::from(tid.bi_lo);
                blk < nblocks
            });
        }
        if !all.is_empty() {
            // SAFETY: allocates output array in `mcxt`.
            let dst =
                unsafe { pg_alloc(mcxt, all.len() * size_of::<CItemPointerData>(), 8, false)? }
                    as *mut CItemPointerData;
            // SAFETY: copies kept TIDs into `dst`.
            unsafe {
                ptr::copy_nonoverlapping(all.as_ptr(), dst, all.len());
                *n_out = all.len() as u32;
                *out = dst;
            }
        }
        Ok(())
    })
}

/// Direct infallible C-ABI export of `sift_col_point_lazy`.
///
/// # Safety
/// `src` must be a valid `SiftColSource*`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_point_lazy(src: *const c_void) -> bool {
    // SAFETY: `src` points to a valid `SiftColSource`.
    unsafe {
        let sp = &*(src as *const SiftColSourceC);
        for i in 0..(sp.nseg.max(0) as usize) {
            if !(*sp.seg.add(i)).ps.is_null() {
                return true;
            }
        }
        false
    }
}

/// C-ABI FFI entrypoint for `sift_col_point_next`.
///
/// # Safety
/// Caller must pass valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_point_next(
    src: *mut c_void,
    out_tids: *mut u64,
    max: u32,
    n_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let sp = src as *mut SiftColSourceC;
        // SAFETY: `sp` points to a valid `SiftColSource`.
        let (nseg, seg_arr, mut pstream) = unsafe { ((*sp).nseg, (*sp).seg, (*sp).pstream) };
        let mut n = 0u32;
        let mut buf = [0u64; 128];
        let mut eb = SiftErrBuf::zeroed();
        while n < max && pstream < nseg {
            // SAFETY: `pstream < nseg`.
            let c = unsafe { &mut *seg_arr.add(pstream as usize) };
            if c.ps.is_null() {
                pstream += 1;
                continue;
            }
            let seg = c.seg;
            // SAFETY: `seg` points to a valid `SiftColSegment`.
            let nsb = unsafe { (*(seg as *const SiftColSegmentC)).nsb };
            let want = (max - n).min(buf.len() as u32);
            let mut got = 0u32;
            // SAFETY: pulls next batch of keys from point stream via `SIFT_HOST_TRY`.
            let st = unsafe {
                r3_c_cseg_point_stream_next_try(c.ps, buf.as_mut_ptr(), want, &mut got, &mut eb)
            };
            if !st.is_ok() {
                // SAFETY: saves `pstream` before returning error.
                unsafe { (*sp).pstream = pstream };
                return Err(err_from_buf(st, &eb));
            }
            let mut sb = u32::MAX;
            let mut mode = 0i32;
            for &key in buf.iter().take(got as usize) {
                let b = block_sb(key_block(key));
                if b != sb {
                    sb = b;
                    // SAFETY: queries unit of superblock.
                    let u = unsafe { r3_c_cseg_unit_of_sb(seg, sb) };
                    if u == SIFT_CUNIT_UNKNOWN {
                        // SAFETY: saves `pstream`.
                        unsafe { (*sp).pstream = pstream };
                        return Err(invariant_err(
                            "sift_col: the addresses of a segment cut by key name no unit",
                        ));
                    }
                    // SAFETY: checks `c.pkept` and `sift_cseg_dirty`.
                    let kept = u < nsb && unsafe { bit_test(c.pkept, u) };
                    if !kept {
                        mode = 0;
                    } else {
                        let mut dirty = false;
                        // SAFETY: queries liveness via `SIFT_HOST_TRY`.
                        let st = unsafe { r3_c_cseg_dirty_try(seg, u, &mut dirty, &mut eb) };
                        if !st.is_ok() {
                            // SAFETY: saves `pstream`.
                            unsafe { (*sp).pstream = pstream };
                            return Err(err_from_buf(st, &eb));
                        }
                        if dirty {
                            mode = 2;
                            // SAFETY: marks unit `u` pending in `c.ppend`.
                            unsafe { bit_set(c.ppend, u) };
                        } else {
                            mode = 1;
                        }
                    }
                }
                if mode == 1 {
                    // SAFETY: `n < max`.
                    unsafe { *out_tids.add(n as usize) = key };
                    n += 1;
                }
            }
            if got == 0 {
                let nw = col_nwords(nsb as usize);
                // SAFETY: copies `c.ppend` into `c.keep`.
                unsafe { ptr::copy_nonoverlapping(c.ppend, c.keep, nw) };
                c.ps = ptr::null_mut();
                pstream += 1;
            }
        }
        // SAFETY: updates `sp->pstream` and `n_out`.
        unsafe {
            (*sp).pstream = pstream;
            *n_out = n;
        }
        Ok(())
    })
}

/// C-ABI FFI entrypoint for `sift_col_point_sel`.
///
/// # Safety
/// Caller must pass valid pointers.
pub unsafe fn sift_rs_col_point_sel(
    unit: *const SiftColUnitC,
    sel: *mut SiftColSelC,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `unit` and `unit.priv_ptr` are valid.
        let cu = unsafe { &*((*unit).priv_ptr as *const ColUnitC) };
        if cu.prow.is_null() {
            // SAFETY: `out` is valid.
            unsafe { *out = -1 };
            return Ok(());
        }
        // SAFETY: `sel` and `cu.src` are valid.
        let (sel_ref, arena) = unsafe { (&mut *sel, (*(cu.src as *const SiftColSourceC)).arena) };
        let nw = sel_ref.nwords as usize;
        // SAFETY: allocates zeroed bitmap in `arena`.
        let keep = unsafe { pg_alloc(arena, nw * size_of::<u64>(), 8, true)? } as *mut u64;
        // SAFETY: `cu.seg` points to a valid `SiftColSegment`.
        let base = unsafe {
            let sbdir = (*(cu.seg as *const SiftColSegmentC)).sbdir;
            (*sbdir.add(cu.u as usize)).rank_base
        };
        for k in 0..(cu.nprow as usize) {
            // SAFETY: `cu.prow[k]` is valid.
            let r = (u64::from(unsafe { *cu.prow.add(k) }).wrapping_sub(base)) as u32;
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `bit_test`.
            if r < sel_ref.n && unsafe { bit_test(sel_ref.bits, r) } {
                // SAFETY: `r < sel_ref.n`.
                unsafe { bit_set(keep, r) };
            }
        }
        // SAFETY: writes `keep` into `sel.bits`, recounts, and writes `out`.
        unsafe {
            ptr::copy_nonoverlapping(keep, sel_ref.bits, nw);
            sift_col_sel_count(sel);
            *out = cu.ppred;
        }
        Ok(())
    })
}

/// C-ABI FFI entrypoint for `sift_col_point_narrow`.
///
/// # Safety
/// Caller must pass valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_point_narrow(
    unit: *const SiftColUnitC,
    sel: *mut SiftColSelC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `unit` and `unit.priv_ptr` are valid.
        let cu = unsafe { &*((*unit).priv_ptr as *const ColUnitC) };
        if cu.prow.is_null() && cu.ptid.is_null() {
            return Ok(());
        }
        // SAFETY: `sel` and `cu.src` are valid.
        let (sel_ref, arena) = unsafe { (&mut *sel, (*(cu.src as *const SiftColSourceC)).arena) };
        let nw = sel_ref.nwords as usize;
        // SAFETY: allocates zeroed bitmap in `arena`.
        let keep = unsafe { pg_alloc(arena, nw * size_of::<u64>(), 8, true)? } as *mut u64;
        if !cu.prow.is_null() {
            // SAFETY: `cu.seg` points to a valid `SiftColSegment`.
            let base = unsafe {
                let sbdir = (*(cu.seg as *const SiftColSegmentC)).sbdir;
                (*sbdir.add(cu.u as usize)).rank_base
            };
            for k in 0..(cu.nprow as usize) {
                // SAFETY: `cu.prow[k]` is valid.
                let r = (u64::from(unsafe { *cu.prow.add(k) }).wrapping_sub(base)) as u32;
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `bit_test`.
                if r < sel_ref.n && unsafe { bit_test(sel_ref.bits, r) } {
                    // SAFETY: `r < sel_ref.n`.
                    unsafe { bit_set(keep, r) };
                }
            }
        } else {
            let mut rows = vec![0u32; (cu.nptid as usize).max(1)];
            let mut n = 0u32;
            crate::guard::host_try(|eb| {
                // SAFETY: resolves TIDs to row ordinals via `SIFT_HOST_TRY`.
                unsafe {
                    r3_c_cunit_find_rows_try(
                        &cu.v,
                        cu.sb,
                        cu.ptid,
                        cu.nptid,
                        rows.as_mut_ptr(),
                        &mut n,
                        eb,
                    )
                }
            })?;
            for &row in rows.iter().take(n as usize) {
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `bit_test`.
                if row < sel_ref.n && unsafe { bit_test(sel_ref.bits, row) } {
                    // SAFETY: `row < sel_ref.n`.
                    unsafe { bit_set(keep, row) };
                }
            }
        }
        // SAFETY: copies narrowed bits, recounts, and updates counters.
        unsafe {
            ptr::copy_nonoverlapping(keep, sel_ref.bits, nw);
            let cnt = sift_col_sel_count(sel);
            let sp = cu.src as *mut SiftColSourceC;
            (*sp).cnt.point_units += 1;
            (*sp).cnt.point_rows += u64::from(cnt);
        }
        Ok(())
    })
}

// ---- scope.c ----

/// Direct infallible C-ABI export of `sift_scope_pairs_distinct`.
///
/// # Safety
/// `p` must point to `n` valid `SiftScopePair` entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_pairs_distinct(p: *mut CSiftScopePair, n: u64) -> u64 {
    let len = n as usize;
    if len == 0 {
        return 0;
    }
    // SAFETY: `p` holds `len` `CSiftScopePair` entries.
    let sl = unsafe { core::slice::from_raw_parts_mut(p, len) };
    sl.sort_unstable();
    let mut k = 0usize;
    for i in 0..len {
        if k == 0 || sl[k - 1] != sl[i] {
            sl[k] = sl[i];
            k += 1;
        }
    }
    k as u64
}

/// C-ABI FFI entrypoint for `sift_scope_columns`.
///
/// # Safety
/// Caller must pass valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_columns(
    index: *mut c_void,
    key_name: *const c_char,
    kept: *mut c_int,
    all: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: delegates relcache inspection via `SIFT_HOST_TRY`.
            unsafe { r3_c_scope_columns_try(index, key_name, kept, all, eb) }
        })?;
        Ok(())
    })
}

/// C-ABI FFI entrypoint for `sift_scope_groups`.
///
/// # Safety
/// Caller must pass valid pointers.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_scope_groups(
    heap: *mut c_void,
    index: *mut c_void,
    ord: c_int,
    km: *mut c_void,
    snap: *mut c_void,
    keys: *const i64,
    nkeys: u32,
    n: *mut u32,
    out: *mut *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: delegates PG btree/relation scan via `SIFT_HOST_TRY`.
            unsafe { r3_c_scope_groups_try(heap, index, ord, km, snap, keys, nkeys, n, out, eb) }
        })?;
        Ok(())
    })
}

/// C-ABI FFI entrypoint for `sift_scope_members`.
///
/// # Safety
/// Caller must pass valid pointers.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_scope_members(
    heap: *mut c_void,
    index: *mut c_void,
    key_name: *const c_char,
    km: *mut c_void,
    snap: *mut c_void,
    keys: *const i64,
    nkeys: c_int,
    n: *mut u32,
    out: *mut *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: delegates PG btree/relation scan via `SIFT_HOST_TRY`.
            unsafe {
                r3_c_scope_members_try(heap, index, key_name, km, snap, keys, nkeys, n, out, eb)
            }
        })?;
        Ok(())
    })
}

/// C-ABI FFI entrypoint for `sift_scope_key_pairs`.
///
/// # Safety
/// Caller must pass valid pointers.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_scope_key_pairs(
    heap: *mut c_void,
    index: *mut c_void,
    key_name: *const c_char,
    km: *mut c_void,
    snap: *mut c_void,
    keys: *const i64,
    nkeys: c_int,
    n: *mut u32,
    out: *mut *mut CSiftScopePair,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: delegates PG btree/relation scan via `SIFT_HOST_TRY`.
            unsafe {
                r3_c_scope_key_pairs_try(heap, index, key_name, km, snap, keys, nkeys, n, out, eb)
            }
        })?;
        Ok(())
    })
}
