//! Live C-ABI cutover for `src/col/f1/store_ops_par.c`.

use crate::guard::host_try;
use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::ffi_guard;
use crate::r3_f1_ws_ffi::abi::{
    SiftF1ScanC, SiftParPartHdrC, SiftParPlanC, SiftSrcUnitC, SiftSrcZoneC, SiftUnitZoneC,
    r3_a_col_rel_first_att, r3_a_f1_idx_reader_ptr, r3_a_f1_tbl_reader_ptr, r3_a_par_end_try,
    r3_a_par_morsel_begin_try, r3_a_par_morsel_try, r3_a_par_unmatched_try, r3_a_rd_begin_try,
    r3_a_rd_close_try, r3_a_rd_has_zone, r3_a_rd_next_try, r3_a_rd_nsb_try, r3_a_rd_open_try,
    r3_a_rd_view_export_try, r3_a_rd_view_size, r3_a_rd_zone_try,
};
use crate::r3_f1_ws_ffi::store_ops_zone::{f1_key_scan_impl, f1_star_prunes_impl};
use crate::r3_f1_ws_ffi::{invariant_err, pg_alloc};

/// Layout-matched C-ABI mirror of `F1ParScan` used by thin C fold helpers.
#[repr(C)]
#[derive(Debug)]
pub struct F1ParScanC {
    pub spec: *const c_void,
    pub heap: *mut c_void,
    pub index: *mut c_void,
    pub keys: *mut c_void,
    pub nkeys: c_int,
    pub quals: *const c_void,
    pub snap: *mut c_void,
    pub stats: *mut c_void,
    pub star: *mut c_void,
    pub emit: *const c_void,
    pub emit_arg: *mut c_void,
    pub cx: *mut HostMemCtx,
    pub view: *const c_void,
    pub fold: *mut c_void,
    pub src: *mut c_void,
    pub key_scan: SiftF1ScanC,
    pub cube: *mut c_void,
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f1_par_begin(
    spec: *const c_void,
    heap: *mut c_void,
    index: *mut c_void,
    keys: *mut c_void,
    nkeys: c_int,
    quals: *const c_void,
    snap: *mut c_void,
    stats: *mut c_void,
    star: *mut c_void,
    emit: *const c_void,
    emit_arg: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if index.is_null() == quals.is_null() {
            return Err(invariant_err(
                "a parallel scan of Format 1 reads a sift_col index by its scan keys or a sift_table by its quals",
            ));
        }
        let cx = crate::r3_f1_ws_ffi::allocset_create(ptr::null_mut(), c"sift f1 parallel scan")?;
        // SAFETY: allocates `F1ParScanC` in `cx`.
        let s = unsafe { pg_alloc(cx, size_of::<F1ParScanC>(), 8, true)? } as *mut F1ParScanC;
        // SAFETY: zero-init `SiftF1ScanC`.
        let mut key_scan: SiftF1ScanC = if !index.is_null() {
            // SAFETY: `index`, `keys`, `spec` are valid.
            unsafe { f1_key_scan_impl(index, keys, nkeys, spec)? }
        } else {
            // SAFETY: C-ABI pointer/struct invariants upheld by caller and host bridge.
            unsafe { core::mem::zeroed() }
        };
        if !index.is_null() {
            // SAFETY: `index`, `star`, `key_scan` are valid.
            unsafe { f1_star_prunes_impl(index, star, &mut key_scan)? };
        }
        // SAFETY: `s` was just allocated; `out` is valid.
        unsafe {
            *s = F1ParScanC {
                spec,
                heap,
                index,
                keys,
                nkeys,
                quals,
                snap,
                stats,
                star,
                emit,
                emit_arg,
                cx,
                view: ptr::null(),
                fold: ptr::null_mut(),
                src: ptr::null_mut(),
                key_scan,
                cube: ptr::null_mut(),
            };
            *out = s.cast();
        }
        Ok(())
    })
}

pub(crate) unsafe fn f1_par_plan_impl(
    heap: *mut c_void,
    index: *mut c_void,
    snap: *mut c_void,
    cx: *mut HostMemCtx,
    out: &mut SiftParPlanC,
) -> Result<(), SiftError> {
    // SAFETY: static reader vtable pointer.
    let rd = unsafe {
        if index.is_null() {
            r3_a_f1_tbl_reader_ptr()
        } else {
            r3_a_f1_idx_reader_ptr()
        }
    };
    let mut src: *mut c_void = ptr::null_mut();
    crate::guard::host_try(|eb| {
        // SAFETY: `rd`, `heap`, `index`, `snap`, `cx` are valid.
        unsafe { r3_a_rd_open_try(rd, heap, index, snap, cx, ptr::null(), &mut src, eb) }
    })?;
    let mut nsb: u32 = 0;
    crate::guard::host_try(|eb| {
        // SAFETY: `rd`, `src` are valid.
        unsafe { r3_a_rd_nsb_try(rd, src, &mut nsb, eb) }
    })?;
    // SAFETY: `rd`, `src` are valid.
    let bytes = unsafe { r3_a_rd_view_size(rd, src) };
    // SAFETY: allocates in CurrentMemoryContext.
    let rref = unsafe { pg_alloc(ptr::null_mut(), size_of::<SiftParPartHdrC>(), 8, true)? }
        as *mut SiftParPartHdrC;
    // SAFETY: `rref` was just allocated.
    unsafe { (*rref).ngranules = nsb };
    // SAFETY: zero-init `out`.
    *out = unsafe { core::mem::zeroed() };
    out.refs = rref.cast();
    out.ref_bytes = size_of::<SiftParPartHdrC>();
    out.nrefs = c_int::from(nsb != 0);
    if nsb == 0 {
        crate::guard::host_try(|eb| {
            // SAFETY: `rd`, `src` are valid.
            unsafe { r3_a_rd_close_try(rd, src, eb) }
        })?;
        return Ok(());
    }
    let nstaged = bytes.div_ceil(size_of::<u64>()) as u32;
    out.nstaged = nstaged;
    // SAFETY: allocates in CurrentMemoryContext.
    out.staged_dead =
        // SAFETY: C-ABI pointer/struct invariants upheld by caller and host bridge.
        unsafe { pg_alloc(ptr::null_mut(), (nstaged.max(1) as usize) * size_of::<u64>(), 8, true)? }
            as *mut u64;
    if bytes > 0 {
        crate::guard::host_try(|eb| {
            // SAFETY: `rd`, `src`, `out.staged_dead` are valid.
            unsafe { r3_a_rd_view_export_try(rd, src, out.staged_dead.cast(), eb) }
        })?;
    }
    crate::guard::host_try(|eb| {
        // SAFETY: `rd`, `src` are valid.
        unsafe { r3_a_rd_close_try(rd, src, eb) }
    })?;
    Ok(())
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_par_plan(
    heap: *mut c_void,
    index: *mut c_void,
    snap: *mut c_void,
    cx: *mut HostMemCtx,
    out: *mut SiftParPlanC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid pointers.
        unsafe { f1_par_plan_impl(heap, index, snap, cx, &mut *out) }
    })
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_par_plan_cb(
    scan: *mut c_void,
    out: *mut SiftParPlanC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `scan` is a valid `F1ParScanC*`.
        let s = unsafe { &*(scan as *const F1ParScanC) };
        // SAFETY: `s` fields and `out` are valid.
        unsafe { f1_par_plan_impl(s.heap, s.index, s.snap, s.cx, &mut *out) }
    })
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_par_morsel_begin(
    scan: *mut c_void,
    view: *const u64,
    nview: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates fold/cube creation via `SIFT_HOST_TRY`.
    unsafe {
        crate::guard::run_host_try(err, |eb| r3_a_par_morsel_begin_try(scan, view, nview, eb))
    }
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_par_morsel(
    scan: *mut c_void,
    into: *mut c_void,
    first: u32,
    n: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates fold drain via `SIFT_HOST_TRY`.
    unsafe { crate::guard::run_host_try(err, |eb| r3_a_par_morsel_try(scan, into, first, n, eb)) }
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_par_zones(
    scan: *mut c_void,
    plan: *const SiftParPlanC,
    attno: i16,
    out: *mut SiftUnitZoneC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `scan` and `plan` are valid.
        let s = unsafe { &*(scan as *const F1ParScanC) };
        // SAFETY: C-ABI pointer/struct invariants upheld by caller and host bridge.
        let pl = unsafe { &*plan };
        // SAFETY: static reader pointer.
        let rd = unsafe {
            if s.index.is_null() {
                r3_a_f1_tbl_reader_ptr()
            } else {
                r3_a_f1_idx_reader_ptr()
            }
        };
        // SAFETY: `s.index` is null or valid Relation.
        let leaf = if s.index.is_null() {
            -1
        } else {
            // SAFETY: C-ABI pointer/struct invariants upheld by caller and host bridge.
            unsafe { r3_a_col_rel_first_att(s.index, attno) }
        };
        // SAFETY: `rd` is valid.
        if !unsafe { r3_a_rd_has_zone(rd) } || leaf < 0 {
            // SAFETY: `ok_out` is valid.
            unsafe { *ok_out = false };
            return Ok(());
        }
        let view = if pl.nstaged > 0 {
            pl.staged_dead.cast()
        } else {
            ptr::null()
        };
        let mut src: *mut c_void = ptr::null_mut();
        // SAFETY: `rd`, `s` fields are valid.
        host_try(|eb| unsafe {
            r3_a_rd_open_try(rd, s.heap, s.index, s.snap, s.cx, view, &mut src, eb)
        })?;
        let ngran = if pl.nrefs > 0 {
            // SAFETY: `pl.refs` points to `SiftParPartHdrC`.
            unsafe { (*(pl.refs as *const SiftParPartHdrC)).ngranules }
        } else {
            0
        };
        for sb in 0..ngran {
            // SAFETY: `out[sb]` is valid.
            let uz = unsafe { &mut *out.add(sb as usize) };
            // SAFETY: zero-init `SiftUnitZoneC`.
            *uz = unsafe { core::mem::zeroed() };
            uz.exact = true;
            crate::guard::host_try(|eb| {
                // SAFETY: `rd`, `src` are valid.
                unsafe { r3_a_rd_begin_try(rd, src, sb, sb + 1, ptr::null(), 0, eb) }
            })?;
            loop {
                // SAFETY: zero-init `SiftSrcUnitC`.
                let mut unit: SiftSrcUnitC = unsafe { core::mem::zeroed() };
                let mut has = false;
                crate::guard::host_try(|eb| {
                    // SAFETY: `rd`, `src`, `unit`, `has`, `eb` are valid.
                    unsafe { r3_a_rd_next_try(rd, src, &mut unit, &mut has, eb) }
                })?;
                if !has {
                    break;
                }
                // SAFETY: zero-init `SiftSrcZoneC`.
                let mut z: SiftSrcZoneC = unsafe { core::mem::zeroed() };
                crate::guard::host_try(|eb| {
                    // SAFETY: `rd`, `src`, `unit`, `z`, `eb` are valid.
                    unsafe { r3_a_rd_zone_try(rd, src, &unit, leaf, &mut z, eb) }
                })?;
                uz.exact &= !z.inexact;
                if z.nvals > z.nnull {
                    if uz.rows > uz.nnull {
                        uz.min = uz.min.min(z.min);
                        uz.max = uz.max.max(z.max);
                    } else {
                        uz.min = z.min;
                        uz.max = z.max;
                    }
                }
                uz.rows += z.nvals;
                uz.nnull += z.nnull;
            }
            uz.vals = uz.rows > uz.nnull;
        }
        crate::guard::host_try(|eb| {
            // SAFETY: `rd`, `src` are valid.
            unsafe { r3_a_rd_close_try(rd, src, eb) }
        })?;
        // SAFETY: `ok_out` is valid.
        unsafe { *ok_out = true };
        Ok(())
    })
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_par_unmatched(
    scan: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates unmatched flush via `SIFT_HOST_TRY`.
    unsafe { crate::guard::run_host_try(err, |eb| r3_a_par_unmatched_try(scan, eb)) }
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_par_end(scan: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: delegates cleanup via `SIFT_HOST_TRY`.
    unsafe { crate::guard::run_host_try(err, |eb| r3_a_par_end_try(scan, eb)) }
}
