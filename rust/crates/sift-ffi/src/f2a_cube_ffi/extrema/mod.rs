//! Exact scalar/time extrema multiplicity, float8 NaN fold, record-offset,
//! and distinct-set helpers mirroring `extrema.h`, `leaf_f8.h`, `access.h`,
//! `dset.h`, and `int.h`.

use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_wire::meas_mask::SiftMeasMask;

use crate::f2a_cube_ffi::abi::{
    SIFT_SCOPE_DSET_CAP, SIFT_SLA_BINS, SIFT_SLA_FLOAT, SIFT_SLA_SKIP, SIFT_SLA_SUMSQ_OVF,
    SiftCI128A8, SiftMeasMaskC, SiftScopeCubeAccC, SiftScopeDSetC, SiftScopeDictMapC,
    SiftScopeDimC, SiftScopeGroupBinsC, SiftScopeGroupExtC, SiftScopeGroupMC, SiftScopeLeafAggC,
    SiftScopeNeedMaskC, SiftScopeShapeC,
};
use crate::f2a_cube_ffi::{palloc, pfree, set_err};

pub(crate) mod dset;

pub(crate) use dset::*;

const SIFT_EXT_TOP2_CNT_SAT: u8 = u8::MAX;

/// Common extrema fields shared by `SiftScopeLeafAggC` and `SiftScopeGroupExtC`.
pub(crate) trait ExtFields {
    fn ext_fields_mut(&mut self) -> (&mut i64, &mut i64, &mut u32, &mut u32, &mut u32, &mut u32);
    fn ext_fields(&self) -> (i64, i64, u32, u32, u32, u32);
}

impl ExtFields for SiftScopeGroupExtC {
    #[inline]
    fn ext_fields_mut(&mut self) -> (&mut i64, &mut i64, &mut u32, &mut u32, &mut u32, &mut u32) {
        (
            &mut self.min,
            &mut self.max,
            &mut self.min_cnt,
            &mut self.max_cnt,
            &mut self.min2_pack,
            &mut self.max2_pack,
        )
    }
    #[inline]
    fn ext_fields(&self) -> (i64, i64, u32, u32, u32, u32) {
        (
            self.min,
            self.max,
            self.min_cnt,
            self.max_cnt,
            self.min2_pack,
            self.max2_pack,
        )
    }
}

impl ExtFields for SiftScopeLeafAggC {
    #[inline]
    fn ext_fields_mut(&mut self) -> (&mut i64, &mut i64, &mut u32, &mut u32, &mut u32, &mut u32) {
        (
            &mut self.min,
            &mut self.max,
            &mut self.min_cnt,
            &mut self.max_cnt,
            &mut self.min2_pack,
            &mut self.max2_pack,
        )
    }
    #[inline]
    fn ext_fields(&self) -> (i64, i64, u32, u32, u32, u32) {
        (
            self.min,
            self.max,
            self.min_cnt,
            self.max_cnt,
            self.min2_pack,
            self.max2_pack,
        )
    }
}

/// Merges extrema from `src` into `dst` for measure `m`.
#[inline]
pub(crate) fn ext_merge_fields<T: ExtFields>(
    shape: &SiftScopeShapeC,
    m: u32,
    has_dst: bool,
    dst: &mut T,
    src: &T,
) {
    let (dmin, dmax, dminc, dmaxc, dmin2, dmax2) = dst.ext_fields_mut();
    let (smin, smax, sminc, smaxc, smin2, smax2) = src.ext_fields();
    ext_merge2(
        shape, m, has_dst, true, dmin, dmax, dminc, dmaxc, dmin2, dmax2, smin, smax, sminc, smaxc,
        smin2, smax2,
    );
}

/// Merges group extrema from `src` into `dst` for measure `m`.
#[inline]
pub(crate) fn ext_merge_group(
    shape: &SiftScopeShapeC,
    m: u32,
    has_dst: bool,
    dst: &mut SiftScopeGroupExtC,
    src: &SiftScopeGroupExtC,
) {
    ext_merge_fields(shape, m, has_dst, dst, src);
}

/// Merges leaf extrema from `src` into `dst` for measure `m`.
#[inline]
pub(crate) fn ext_merge_leaf(
    shape: &SiftScopeShapeC,
    m: u32,
    has_dst: bool,
    dst: &mut SiftScopeLeafAggC,
    src: &SiftScopeLeafAggC,
) {
    ext_merge_fields(shape, m, has_dst, dst, src);
}

#[inline]
pub(crate) fn i128_from_a8(v: SiftCI128A8) -> i128 {
    ((v.hi as i128) << 64) | (v.lo as u128 as i128)
}

#[inline]
pub(crate) fn i128_to_a8(v: i128) -> SiftCI128A8 {
    let u = v as u128;
    SiftCI128A8 {
        lo: u as u64,
        hi: (u >> 64) as u64,
    }
}

#[inline]
pub(crate) fn mm_test(m: SiftMeasMaskC, bit: u32) -> bool {
    m.to_wire().test(bit)
}

#[inline]
pub(crate) fn mm_set(m: &mut SiftMeasMaskC, bit: u32) {
    let mut w = m.to_wire();
    w.set(bit);
    *m = SiftMeasMaskC::from_wire(w);
}

#[inline]
pub(crate) fn mm_any(m: SiftMeasMaskC) -> bool {
    m.to_wire().any()
}

#[inline]
pub(crate) fn mm_eq(a: SiftMeasMaskC, b: SiftMeasMaskC) -> bool {
    a.w == b.w
}

#[inline]
pub(crate) fn mm_low_bits(n: u32) -> SiftMeasMaskC {
    SiftMeasMaskC::from_wire(SiftMeasMask::low_bits(n))
}

#[inline]
pub(crate) fn mm_or(a: SiftMeasMaskC, b: SiftMeasMaskC) -> SiftMeasMaskC {
    SiftMeasMaskC::from_wire(a.to_wire().or(b.to_wire()))
}

#[inline]
pub(crate) fn mm_and(a: SiftMeasMaskC, b: SiftMeasMaskC) -> SiftMeasMaskC {
    SiftMeasMaskC::from_wire(a.to_wire().and(b.to_wire()))
}

#[inline]
pub(crate) fn mm_andnot(a: SiftMeasMaskC, b: SiftMeasMaskC) -> SiftMeasMaskC {
    SiftMeasMaskC::from_wire(a.to_wire().andnot(b.to_wire()))
}

#[inline]
pub(crate) fn mm_popcount(m: SiftMeasMaskC) -> u32 {
    m.to_wire().popcount()
}

#[inline]
pub(crate) fn mm_popcount_below(m: SiftMeasMaskC, bit: u32) -> u32 {
    m.to_wire().popcount_below(bit)
}

#[inline]
pub(crate) fn f8_cmp(a: f64, b: f64) -> i32 {
    let an = a.is_nan();
    let bn = b.is_nan();
    if an || bn {
        i32::from(an) - i32::from(bn)
    } else {
        i32::from(a > b) - i32::from(a < b)
    }
}

#[inline]
pub(crate) fn f8_signaling(x: f64) -> bool {
    x.is_nan() && (x.to_bits() & 0x0008_0000_0000_0000) == 0
}

#[inline]
fn f8_nan_kept(prev: f64, x: f64, sum: f64) -> bool {
    !f8_signaling(prev)
        && !f8_signaling(x)
        && !(prev.is_nan() && x.is_infinite())
        && !(prev.is_infinite() && x.is_nan())
        && (!prev.is_nan() || sum.to_bits() == prev.to_bits())
        && (!x.is_nan() || sum.to_bits() == x.to_bits())
}

#[inline]
pub(crate) fn f8_add_kept(sum: &mut f64, x: f64) -> bool {
    let prev = *sum;
    *sum = prev + x;
    !sum.is_nan() || f8_nan_kept(prev, x, *sum)
}

#[inline]
pub(crate) fn leaf_add_f(l: &mut SiftScopeLeafAggC, x: f64) {
    if !f8_add_kept(&mut l.sum_f, x) {
        l.zflags |= SIFT_SLA_SKIP;
    }
}

#[inline]
pub(crate) fn shape_nbins(s: &SiftScopeShapeC) -> u32 {
    if s.dim_bins && mm_any(s.bin_meas) {
        mm_popcount(s.bin_meas)
    } else {
        0
    }
}

#[inline]
pub(crate) fn shape_bin_ord(s: &SiftScopeShapeC, m: u32) -> u32 {
    mm_popcount_below(s.bin_meas, m)
}

#[inline]
pub(crate) fn rec_size(s: &SiftScopeShapeC, nk: u32) -> usize {
    let nmeas = usize::from(s.nmeas);
    let ext_sz = if s.minmax {
        size_of::<SiftScopeGroupExtC>()
    } else {
        0
    };
    (nk as usize + 1) * size_of::<i64>()
        + nmeas * (size_of::<SiftScopeGroupMC>() + ext_sz)
        + (shape_nbins(s) as usize) * size_of::<SiftScopeGroupBinsC>()
}

#[inline]
pub(crate) unsafe fn dim_rec(s: &SiftScopeShapeC, d: &SiftScopeDimC, i: u32) -> *mut c_char {
    // SAFETY: caller ensures `i < d.cap` and `d.groups` is valid.
    unsafe { d.groups.add((i as usize) * rec_size(s, u32::from(d.nk))) }
}

#[inline]
pub(crate) fn rec_key(rec: *const c_char) -> *const i64 {
    rec.cast::<i64>()
}

#[inline]
pub(crate) unsafe fn rec_cnt_mut(rec: *mut c_char, nk: u32) -> *mut u64 {
    // SAFETY: `rec` holds `nk` i64 keys followed by a u64 row count.
    unsafe { rec.cast::<i64>().add(nk as usize).cast::<u64>() }
}

#[inline]
pub(crate) unsafe fn rec_m_mut(rec: *mut c_char, nk: u32) -> *mut SiftScopeGroupMC {
    // SAFETY: `SiftScopeGroupM` array immediately follows `(nk + 1)` 8-byte words.
    unsafe {
        rec.cast::<i64>()
            .add(nk as usize + 1)
            .cast::<SiftScopeGroupMC>()
    }
}

#[inline]
pub(crate) unsafe fn rec_ext_mut(
    s: &SiftScopeShapeC,
    rec: *mut c_char,
    nk: u32,
) -> *mut SiftScopeGroupExtC {
    let off =
        (nk as usize + 1) * size_of::<i64>() + usize::from(s.nmeas) * size_of::<SiftScopeGroupMC>();
    // SAFETY: `SiftScopeGroupExt` array follows the `SiftScopeGroupM` array when `s.minmax`.
    unsafe { rec.add(off).cast::<SiftScopeGroupExtC>() }
}

#[inline]
pub(crate) unsafe fn rec_bins_mut(
    s: &SiftScopeShapeC,
    rec: *mut c_char,
    nk: u32,
) -> *mut SiftScopeGroupBinsC {
    let ext_sz = if s.minmax {
        size_of::<SiftScopeGroupExtC>()
    } else {
        0
    };
    let off = (nk as usize + 1) * size_of::<i64>()
        + usize::from(s.nmeas) * (size_of::<SiftScopeGroupMC>() + ext_sz);
    // SAFETY: `SiftScopeGroupBins` array follows ext/m arrays when `s.dim_bins`.
    unsafe { rec.add(off).cast::<SiftScopeGroupBinsC>() }
}

#[inline]
pub(crate) fn leaf_flags(s: &SiftScopeShapeC, m: u32) -> u16 {
    let mut f = 0u16;
    if mm_test(s.float_meas, m) {
        f |= SIFT_SLA_FLOAT;
    }
    if mm_test(s.bin_meas, m) {
        f |= SIFT_SLA_BINS;
    }
    f
}

#[inline]
pub(crate) fn need_group_mask(n: SiftScopeNeedMaskC, ndims: u32, nrollups: u32) -> u16 {
    let dmask = if ndims > 0 {
        (n.dim_mask & ((1u32 << ndims) - 1)) as u16
    } else {
        0
    };
    let rmask = if nrollups > 0 {
        (n.rollup_mask & ((1u16 << nrollups) - 1)) << ndims
    } else {
        0
    };
    dmask | rmask
}

#[inline]
pub(crate) fn meas_cmp_shape(s: &SiftScopeShapeC, m: u32, x: i64, y: i64) -> i32 {
    if !mm_test(s.float_meas, m) {
        i32::from(x > y) - i32::from(x < y)
    } else {
        f8_cmp(f64::from_bits(x as u64), f64::from_bits(y as u64))
    }
}

#[inline]
pub(crate) fn bin_idx(s: &SiftScopeShapeC, bin_cut: *const [f64; 2], m: u32, v: i64) -> usize {
    // SAFETY: caller ensures `bin_cut` is non-null with at least `m + 1` entries.
    let cut = unsafe { *bin_cut.add(m as usize) };
    sift_f2_cube::shape::bin_idx_cut(mm_test(s.float_meas, m), cut, v)
}

#[inline]
pub(crate) fn shape_bin_add(
    sh: &SiftScopeShapeC,
    bin_cut: *const [f64; 2],
    l: &mut SiftScopeLeafAggC,
    m: u32,
    v: i64,
) {
    if !mm_test(sh.bin_meas, m) {
        return;
    }
    if bin_cut.is_null() {
        l.zflags &= !SIFT_SLA_BINS;
        return;
    }
    l.zflags |= SIFT_SLA_BINS;
    let idx = bin_idx(sh, bin_cut, m, v);
    l.bin_n[idx] = l.bin_n[idx].wrapping_add(1);
}

#[inline]
pub(crate) fn leaf_bin_merge(l: &mut SiftScopeLeafAggC, o: &SiftScopeLeafAggC) {
    if (l.zflags & SIFT_SLA_BINS) == 0 || (o.zflags & SIFT_SLA_BINS) == 0 {
        l.zflags &= !SIFT_SLA_BINS;
        return;
    }
    for b in 0..5 {
        l.bin_n[b] = l.bin_n[b].wrapping_add(o.bin_n[b]);
    }
}

#[inline]
pub(crate) fn leaf_bin_sub(l: &mut SiftScopeLeafAggC, o: &SiftScopeLeafAggC) {
    if (l.zflags & SIFT_SLA_BINS) == 0 || (o.zflags & SIFT_SLA_BINS) == 0 {
        l.zflags &= !SIFT_SLA_BINS;
        return;
    }
    for b in 0..5 {
        l.bin_n[b] = l.bin_n[b].wrapping_sub(o.bin_n[b]);
    }
}

use sift_f2_cube::shape::{ext_pack_cnt, ext_pack_delta, ext_pack_make};

#[inline]
const fn cmp3_i64(a: i64, b: i64) -> i32 {
    if a > b {
        1
    } else if a < b {
        -1
    } else {
        0
    }
}

#[inline]
fn ext_sub_bound(matched: bool, dcnt: &mut u64, scnt: u64) -> bool {
    if !matched {
        return false;
    }
    if *dcnt > 0 && scnt > 0 && *dcnt > scnt {
        *dcnt -= scnt;
        return false;
    }
    *dcnt = 0;
    true
}
