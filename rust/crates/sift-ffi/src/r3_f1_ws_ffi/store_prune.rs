//! Live C-ABI cutover for `src/col/f1/store_prune.c`.

use crate::guard::host_try;
use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::ffi_guard;
use crate::flip2_f1::src_zone::SiftSrcPruneC;
use crate::flip2_f1::store_card::SiftSrcLeafC;
use crate::r3_f1_ws_ffi::abi::{
    SCV_I32, SCV_I64, SIFT_SRC_MAX_BOUNDS, SIFT_SRC_MAX_SETS, SSN_ISNULL, SiftF1RangeC,
    SiftF1ScanC, SiftSrcBoundC, r3_a_col_set_bound, r3_a_rd_begin_try, r3_a_rd_nsb_try,
    r3_a_srcfold_bounds_try, r3_a_srcfold_range_try, sift_srcfold_nranges, sift_srcfold_nsets,
};
use crate::r3_f1_ws_ffi::abi_src::SiftF1SrcC;
use crate::r3_f1_ws_ffi::reader::sift_f1_idx_colsource;
use crate::r3_f1_ws_ffi::{invariant_err, pg_alloc};

#[inline]
unsafe fn int_leaf(s: *const SiftF1SrcC, slot: c_int) -> *const SiftSrcLeafC {
    // SAFETY: `s` is a valid `SiftF1Src` and `slot` indexes `col_leaf`.
    let l = unsafe { (*s).col_leaf[slot as usize] };
    if l.is_null() {
        return ptr::null();
    }
    // SAFETY: `l` is non-null.
    let lr = unsafe { &*l };
    if lr.wide || (lr.vtype != SCV_I32 && lr.vtype != SCV_I64) {
        ptr::null()
    } else {
        l
    }
}

unsafe fn bound_entry(
    l: &SiftSrcLeafC,
    has_lo: bool,
    lo: i64,
    has_hi: bool,
    hi: i64,
    nvals: c_int,
    vals: *const i64,
) -> Result<SiftSrcPruneC, SiftError> {
    let mut e = SiftSrcPruneC {
        leaf: l.id,
        lo: if has_lo { lo } else { i64::MIN },
        hi: if has_hi { hi } else { i64::MAX },
        nvals,
        vals,
        any: false,
        nkids: 0,
        kids: ptr::null(),
        nulltest: 0,
        strs: ptr::null_mut(),
    };
    if nvals == 0 && has_lo && has_hi && lo == hi {
        // SAFETY: allocates in `CurrentMemoryContext`.
        let one = unsafe { pg_alloc(ptr::null_mut(), size_of::<i64>(), 8, false)? } as *mut i64;
        // SAFETY: `one` was just allocated.
        unsafe { *one = lo };
        e.nvals = 1;
        e.vals = one;
    }
    Ok(e)
}

unsafe fn set_entry(
    s: *const SiftF1SrcC,
    quals: *const c_void,
    set: c_int,
    out: &mut SiftSrcPruneC,
) -> Result<bool, SiftError> {
    // SAFETY: `quals` is valid.
    let nranges = unsafe { sift_srcfold_nranges(quals, set) };
    // SAFETY: allocates in `CurrentMemoryContext`.
    let kids = unsafe {
        pg_alloc(
            ptr::null_mut(),
            (nranges.max(1) as usize) * size_of::<SiftSrcPruneC>(),
            8,
            false,
        )?
    } as *mut SiftSrcPruneC;
    for i in 0..nranges {
        // SAFETY: zero-init `SiftSrcBoundC` array.
        let mut bd: [SiftSrcBoundC; SIFT_SRC_MAX_BOUNDS] = unsafe { core::mem::zeroed() };
        let mut nb: c_int = 0;
        // SAFETY: `quals`, `bd`, `nb`, `eb` are valid.
        host_try(|eb| unsafe {
            r3_a_srcfold_range_try(quals, set, i, bd.as_mut_ptr(), &mut nb, eb)
        })?;
        // SAFETY: allocates in `CurrentMemoryContext`.
        let ands = unsafe {
            pg_alloc(
                ptr::null_mut(),
                (nb.max(1) as usize) * size_of::<SiftSrcPruneC>(),
                8,
                false,
            )?
        } as *mut SiftSrcPruneC;
        let mut n: c_int = 0;
        for b in bd.iter().take(nb.max(0) as usize) {
            // SAFETY: `s` is valid.
            let l = unsafe { int_leaf(s, b.slot) };
            if !l.is_null() {
                // SAFETY: `l` is valid.
                let lr = unsafe { &*l };
                let item = if b.isnull {
                    SiftSrcPruneC {
                        leaf: lr.id,
                        lo: 0,
                        hi: 0,
                        nvals: 0,
                        vals: ptr::null(),
                        any: false,
                        nkids: 0,
                        kids: ptr::null(),
                        nulltest: SSN_ISNULL,
                        strs: ptr::null_mut(),
                    }
                } else {
                    // SAFETY: `lr` is valid.
                    unsafe { bound_entry(lr, b.has_lo, b.lo, b.has_hi, b.hi, 0, ptr::null())? }
                };
                // SAFETY: `n < nb`.
                unsafe { *ands.add(n as usize) = item };
                n += 1;
            }
        }
        if n == 0 {
            return Ok(false);
        }
        // SAFETY: `i < nranges` and `n >= 1`.
        unsafe {
            *kids.add(i as usize) = if n == 1 {
                *ands
            } else {
                SiftSrcPruneC {
                    leaf: 0,
                    lo: 0,
                    hi: 0,
                    nvals: 0,
                    vals: ptr::null(),
                    any: false,
                    nkids: n,
                    kids: ands,
                    nulltest: 0,
                    strs: ptr::null_mut(),
                }
            };
        }
    }
    *out = SiftSrcPruneC {
        leaf: 0,
        lo: 0,
        hi: 0,
        nvals: 0,
        vals: ptr::null(),
        any: true,
        nkids: nranges,
        kids,
        nulltest: 0,
        strs: ptr::null_mut(),
    };
    Ok(nranges > 0)
}

unsafe fn bind_bound(s: *mut SiftF1SrcC, scan: &SiftF1ScanC) {
    // SAFETY: `s` points to a valid `SiftF1Src`.
    let lay = unsafe { (*s).lay };
    // SAFETY: `lay` is non-null.
    let nleaves = unsafe { (*lay).nleaves } as usize;
    for i in 0..nleaves {
        // SAFETY: `lay.leaf[i]` is valid.
        let l = unsafe { &*(*lay).leaf.add(i) };
        if l.attno == scan.bound_att
            && l.parent < 0
            && l.path.is_null()
            && !l.lossy
            && !l.wide
            && l.scale == 0
            && (l.vtype == SCV_I32 || l.vtype == SCV_I64)
        {
            // SAFETY: `s->src` is a valid `SiftF1Idx*`.
            unsafe {
                r3_a_col_set_bound(sift_f1_idx_colsource((*s).src), l.id, scan.bound);
            }
            return;
        }
    }
}

pub(crate) unsafe fn f1_src_prune_begin_impl(
    s: *mut c_void,
    scan: &SiftF1ScanC,
) -> Result<(), SiftError> {
    let sp = s as *mut SiftF1SrcC;
    // SAFETY: `sp` points to a valid `SiftF1Src`.
    let (rd, src, quals, is_table) = unsafe {
        (
            (*sp).rd,
            (*sp).src,
            (*sp).quals as *const c_void,
            (*sp).r#in.is_table,
        )
    };
    let mut nsb: u32 = 0;
    // SAFETY: `rd`, `src`, `nsb`, `eb` are valid.
    host_try(|eb| unsafe { r3_a_rd_nsb_try(rd, src, &mut nsb, eb) })?;
    let cap = SIFT_SRC_MAX_BOUNDS + SIFT_SRC_MAX_SETS + (scan.nprunes.max(0) as usize);
    // SAFETY: allocates in `CurrentMemoryContext`.
    let prune =
        // SAFETY: C-ABI pointer/struct invariants upheld by caller and host bridge.
        unsafe { pg_alloc(ptr::null_mut(), cap.max(1) * size_of::<SiftSrcPruneC>(), 8, true)? }
            as *mut SiftSrcPruneC;

    // SAFETY: zero-init `SiftSrcBoundC` array.
    let mut bound: [SiftSrcBoundC; SIFT_SRC_MAX_BOUNDS] = unsafe { core::mem::zeroed() };
    let mut nb: c_int = 0;
    if !quals.is_null() {
        // SAFETY: `quals`, `bound`, `nb`, `eb` are valid.
        host_try(|eb| unsafe { r3_a_srcfold_bounds_try(quals, bound.as_mut_ptr(), &mut nb, eb) })?;
    }
    let mut np: c_int = 0;
    for b in bound.iter().take(nb.max(0) as usize) {
        // SAFETY: `sp` is valid.
        let l = unsafe { int_leaf(sp, b.slot) };
        if !l.is_null() {
            // SAFETY: `l` is valid and `np < cap`.
            let e = unsafe { bound_entry(&*l, b.has_lo, b.lo, b.has_hi, b.hi, b.nvals, b.vals)? };
            // SAFETY: `np < cap`.
            unsafe { *prune.add(np as usize) = e };
            np += 1;
        }
    }
    if !quals.is_null() {
        // SAFETY: `quals` is valid.
        let nsets = unsafe { sift_srcfold_nsets(quals) };
        for i in 0..nsets {
            // SAFETY: `prune[np]` is within `cap`.
            if unsafe { set_entry(sp, quals, i, &mut *prune.add(np as usize))? } {
                np += 1;
            }
        }
    }
    if !is_table {
        for i in 0..(scan.nprunes.max(0) as usize) {
            // SAFETY: `scan.prunes[i]` and `prune[np]` are valid.
            unsafe { *prune.add(np as usize) = *scan.prunes.add(i) };
            np += 1;
        }
        if !scan.bound.is_null() {
            // SAFETY: `sp` and `scan` are valid.
            unsafe { bind_bound(sp, scan) };
        }
    }
    // SAFETY: `sp` points to a valid `SiftF1Src`.
    unsafe {
        (*sp).prune = prune as *const SiftSrcPruneC;
        (*sp).nprune = np;
    }
    let (sb_lo, sb_hi) = if scan.range.is_null() {
        (0, nsb)
    } else {
        // SAFETY: `scan.range` is non-null.
        let r = unsafe { &*scan.range };
        (r.sb_lo, r.sb_hi.min(nsb))
    };
    // SAFETY: `rd`, `src`, `prune`, `eb` are valid.
    host_try(|eb| unsafe { r3_a_rd_begin_try(rd, src, sb_lo, sb_hi, prune, np, eb) })
}

pub(crate) unsafe fn f1_source_range_impl(
    s: *mut c_void,
    range: &SiftF1RangeC,
    cube: *const c_void,
) -> Result<(), SiftError> {
    let sp = s as *const SiftF1SrcC;
    // SAFETY: `sp` points to a valid `SiftF1Src`.
    let (s_view, s_cube, in_unit, indexoid, rd, src, prune, nprune) = unsafe {
        (
            (*sp).view,
            (*sp).cube,
            (*sp).in_unit,
            (*sp).r#in.indexoid,
            (*sp).rd,
            (*sp).src,
            (*sp).prune,
            (*sp).nprune,
        )
    };
    if range.view != s_view || cube != s_cube || in_unit {
        return Err(invariant_err(format!(
            "a Format 1 source of relation {indexoid} begins a range of another view or sink, or before its last range ended"
        )));
    }
    let mut nsb: u32 = 0;
    // SAFETY: `rd`, `src`, `nsb`, `eb` are valid.
    host_try(|eb| unsafe { r3_a_rd_nsb_try(rd, src, &mut nsb, eb) })?;
    // SAFETY: `rd`, `src`, `prune`, `eb` are valid.
    // SAFETY: C-ABI pointer/struct invariants upheld by caller and host bridge.
    host_try(|eb| unsafe {
        r3_a_rd_begin_try(
            rd,
            src,
            range.sb_lo,
            range.sb_hi.min(nsb),
            prune,
            nprune,
            eb,
        )
    })
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_source_range(
    base: *mut c_void,
    range: *const SiftF1RangeC,
    cube: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid pointers.
        unsafe { f1_source_range_impl(base, &*range, cube) }
    })
}
