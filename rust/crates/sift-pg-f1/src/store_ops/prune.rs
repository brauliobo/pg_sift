//! Live C-ABI cutover for `src/col/f1/store_prune.c`.

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_host::SiftError;

use crate::abi::src::SiftF1SrcC;
use crate::abi::ws::{
    SCV_I32, SCV_I64, SIFT_SRC_MAX_BOUNDS, SIFT_SRC_MAX_SETS, SSN_ISNULL, SiftF1RangeC,
    SiftF1ScanC, SiftSrcBoundC, rd_begin_try, rd_nsb_try, sift_col_set_bound, sift_srcfold_nranges,
    sift_srcfold_nsets, srcfold_bounds_try, srcfold_range_try,
};
use crate::common::invariant_err;
use crate::common::pg_alloc_aligned as pg_alloc;
use crate::core::src_zone::SiftSrcPruneC;
use crate::core::store_card::SiftSrcLeafC;
use crate::reader::sift_f1_idx_colsource;

#[inline]
fn int_leaf(s: &SiftF1SrcC, slot: c_int) -> *const SiftSrcLeafC {
    // SAFETY: `s` is a valid `SiftF1Src` and `slot` indexes `col_leaf`.
    let l = s.col_leaf[slot as usize];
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
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let nranges = sift_srcfold_nranges(quals, set);
        let kids = pg_alloc(
            ptr::null_mut(),
            (nranges.max(1) as usize) * size_of::<SiftSrcPruneC>(),
            8,
            false,
        )? as *mut SiftSrcPruneC;
        for i in 0..nranges {
            let mut bd: [SiftSrcBoundC; SIFT_SRC_MAX_BOUNDS] = core::mem::zeroed();
            let nb = srcfold_range_try(quals, set, i, bd.as_mut_ptr())?;
            let ands = pg_alloc(
                ptr::null_mut(),
                (nb.max(1) as usize) * size_of::<SiftSrcPruneC>(),
                8,
                false,
            )? as *mut SiftSrcPruneC;
            let mut n: c_int = 0;
            for b in bd.iter().take(nb.max(0) as usize) {
                let l = int_leaf(&*(s), b.slot);
                if !l.is_null() {
                    let lr = &*l;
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
                        bound_entry(lr, b.has_lo, b.lo, b.has_hi, b.hi, 0, ptr::null())?
                    };
                    *ands.add(n as usize) = item;
                    n += 1;
                }
            }
            if n == 0 {
                return Ok(false);
            }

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
}

fn bind_bound(s: &mut SiftF1SrcC, scan: &SiftF1ScanC) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let lay = s.lay;
        let nleaves = (*lay).nleaves as usize;
        for i in 0..nleaves {
            let l = &*(*lay).leaf.add(i);
            if l.attno == scan.bound_att
                && l.parent < 0
                && l.path.is_null()
                && !l.lossy
                && !l.wide
                && l.scale == 0
                && (l.vtype == SCV_I32 || l.vtype == SCV_I64)
            {
                sift_col_set_bound(sift_f1_idx_colsource(s.src), l.id, scan.bound.cast());

                return;
            }
        }
    }
}

pub(crate) unsafe fn f1_src_prune_begin_impl(
    s: *mut c_void,
    scan: &SiftF1ScanC,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let sp = s as *mut SiftF1SrcC;
        let (rd, src, quals, is_table) = (
            (*sp).rd,
            (*sp).src,
            (*sp).quals as *const c_void,
            (*sp).r#in.is_table,
        );
        let nsb = rd_nsb_try(rd, src)?;
        let cap = SIFT_SRC_MAX_BOUNDS + SIFT_SRC_MAX_SETS + (scan.nprunes.max(0) as usize);
        let prune = pg_alloc(
            ptr::null_mut(),
            cap.max(1) * size_of::<SiftSrcPruneC>(),
            8,
            true,
        )? as *mut SiftSrcPruneC;

        let mut bound: [SiftSrcBoundC; SIFT_SRC_MAX_BOUNDS] = core::mem::zeroed();
        let mut nb: c_int = 0;
        if !quals.is_null() {
            nb = srcfold_bounds_try(quals, bound.as_mut_ptr())?;
        }
        let mut np: c_int = 0;
        for b in bound.iter().take(nb.max(0) as usize) {
            let l = int_leaf(&*(sp), b.slot);
            if !l.is_null() {
                let e = bound_entry(&*l, b.has_lo, b.lo, b.has_hi, b.hi, b.nvals, b.vals)?;
                *prune.add(np as usize) = e;
                np += 1;
            }
        }
        if !quals.is_null() {
            let nsets = sift_srcfold_nsets(quals);
            for i in 0..nsets {
                if set_entry(sp, quals, i, &mut *prune.add(np as usize))? {
                    np += 1;
                }
            }
        }
        if !is_table {
            for i in 0..(scan.nprunes.max(0) as usize) {
                *prune.add(np as usize) = *scan.prunes.add(i);
                np += 1;
            }
            if !scan.bound.is_null() {
                bind_bound(&mut *(sp), scan);
            }
        }
        {
            (*sp).prune = prune as *const SiftSrcPruneC;
            (*sp).nprune = np;
        }
        let (sb_lo, sb_hi) = if scan.range.is_null() {
            (0, nsb)
        } else {
            let r = &*scan.range;
            (r.sb_lo, r.sb_hi.min(nsb))
        };
        rd_begin_try(rd, src, sb_lo, sb_hi, prune, np)
    }
}

pub(crate) unsafe fn f1_source_range_impl(
    s: *mut c_void,
    range: &SiftF1RangeC,
    cube: *const c_void,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let sp = s as *const SiftF1SrcC;
        let (s_view, s_cube, in_unit, indexoid, rd, src, prune, nprune) = (
            (*sp).view,
            (*sp).cube,
            (*sp).in_unit,
            (*sp).r#in.indexoid,
            (*sp).rd,
            (*sp).src,
            (*sp).prune,
            (*sp).nprune,
        );
        if range.view != s_view || cube != s_cube || in_unit {
            return Err(invariant_err(format!(
                "a Format 1 source of relation {indexoid} begins a range of another view or sink, or before its last range ended"
            )));
        }
        let nsb = rd_nsb_try(rd, src)?;
        rd_begin_try(rd, src, range.sb_lo, range.sb_hi.min(nsb), prune, nprune)
    }
}

/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
pub(crate) unsafe fn sift_rs_f1_source_range(
    base: *mut c_void,
    range: *const SiftF1RangeC,
    cube: *const c_void,
) -> Result<(), SiftError> {
    // SAFETY: caller provides valid pointers.
    unsafe { f1_source_range_impl(base, &*range, cube) }
}
