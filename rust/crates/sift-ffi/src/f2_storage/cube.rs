//! C-ABI FFI exports for Format 2 scope cube helpers (`dset_filter.c`,
//! `dayblock_widen.c`, `same.c`), part 1 of 2 (with `cube_fit.rs`).

#[cfg(feature = "host-pg")]
use crate::f2a_cube_ffi::cube::ops::{sift_scube_dset_append, sift_scube_dset_ids};
#[cfg(feature = "host-pg")]
use crate::f2a_cube_ffi::cube::{sift_scope_shape_equal, sift_scube_measure_cmp, sift_scube_sort};
use core::ffi::{c_char, c_void};
use core::ptr;
#[cfg(feature = "host-pg")]
use core::slice;

use sift_f2_cube::shape::{SIFT_SLA_BINS, SIFT_SLA_FLOAT};
use sift_f2_wire::meas_mask::{SIFT_SCOPE_MEAS_CAP, SIFT_SCOPE_MEAS_WORDS, SiftMeasMask};

use crate::f2_storage::{host_palloc, host_pfree};

const SIFT_SCOPE_DIMS_CAP: usize = 8;
const SIFT_SCOPE_ROLLUPS_CAP: usize = 4;
const SIFT_SCOPE_RDIMS_CAP: usize = 6;
const SIFT_SCOPE_DSETS_CAP: usize = 4;
const SIFT_SCOPE_MAP_KEY_BYTES: usize = 64;
const SIFT_SCOPE_LIST_MAX: usize = 4;
const SIFT_SCOPE_LIST_ENUM_MAX: usize = 12;
const SIFT_SCOPE_LIST_VAL_BYTES: usize = 64;

#[cfg(feature = "host-pg")]
const SIFT_SAME_TIME: u32 = 1 << 0;
#[cfg(feature = "host-pg")]
const SIFT_SAME_EXTREMES: u32 = 1 << 1;
#[cfg(feature = "host-pg")]
const SIFT_SAME_DSETS: u32 = 1 << 2;

/// 128-bit integer with 8-byte alignment matching `SiftCI128_a8`.
#[repr(C, align(8))]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftCI128A8 {
    pub lo: u64,
    pub hi: u64,
}

/// C-ABI mirror of `SiftMeasMask` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftMeasMaskC {
    pub w: [u64; SIFT_SCOPE_MEAS_WORDS],
}

impl SiftMeasMaskC {
    #[inline]
    pub(crate) fn to_wire(self) -> SiftMeasMask {
        SiftMeasMask::new(self.w[0], self.w[1])
    }

    #[inline]
    pub(crate) fn from_wire(m: SiftMeasMask) -> Self {
        Self { w: m.w }
    }
}

/// C-ABI mirror of `SiftScopeRollupDef`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftScopeRollupDefC {
    pub nd: u8,
    pub dim: [u8; SIFT_SCOPE_RDIMS_CAP],
}

/// C-ABI mirror of `SiftScopeShape`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftScopeShapeC {
    pub nmeas: u16,
    pub ndims: u16,
    pub float_meas: SiftMeasMaskC,
    pub bin_meas: SiftMeasMaskC,
    pub nrollups: u8,
    pub ndsets: u8,
    pub minmax: bool,
    pub dim_bins: bool,
    pub rollup: [SiftScopeRollupDefC; SIFT_SCOPE_ROLLUPS_CAP],
}

/// C-ABI mirror of `SiftScopeNeedMask`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeNeedMaskC {
    pub meas_mask: SiftMeasMaskC,
    pub dim_mask: u32,
    pub map_mask: SiftMeasMaskC,
    pub rollup_mask: u16,
    pub dset_mask: u8,
    pub distinct: bool,
    pub dim_bins: bool,
}

/// C-ABI mirror of `SiftScopeLeafAgg`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeLeafAggC {
    pub sum: SiftCI128A8,
    pub sumsq: SiftCI128A8,
    pub nnull: u64,
    pub min: i64,
    pub max: i64,
    pub sum_f: f64,
    pub bin_n: [u64; 5],
    pub min_cnt: u32,
    pub max_cnt: u32,
    pub min2_pack: u32,
    pub max2_pack: u32,
    pub zflags: u16,
}

/// C-ABI mirror of `SiftScopeGroupM` value union.
#[repr(C)]
#[derive(Copy, Clone)]
pub union SiftScopeGroupMVal {
    pub sum: SiftCI128A8,
    pub sum_f: f64,
}

impl core::fmt::Debug for SiftScopeGroupMVal {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("SiftScopeGroupMVal")
    }
}

/// C-ABI mirror of `SiftScopeGroupM`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopeGroupMC {
    pub nn: u64,
    pub val: SiftScopeGroupMVal,
}

/// C-ABI mirror of `SiftScopeGroupExt`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeGroupExtC {
    pub min: i64,
    pub max: i64,
    pub min_cnt: u32,
    pub max_cnt: u32,
    pub min2_pack: u32,
    pub max2_pack: u32,
}

/// C-ABI mirror of `SiftScopeGroupBins`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeGroupBinsC {
    pub bin_n: [u64; 5],
}

/// C-ABI mirror of `SiftScopeDim`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopeDimC {
    pub ngroups: u32,
    pub cap: u32,
    pub overflow: bool,
    pub nk: u8,
    pub unsorted: bool,
    pub ht: *mut u16,
    pub ht_cap: u32,
    pub groups: *mut c_char,
}

/// C-ABI mirror of `SiftScopeDSet`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopeDSetC {
    pub n: u32,
    pub sorted: u32,
    pub cap: u32,
    pub ids: *mut i64,
    pub overflow: bool,
}

/// C-ABI mirror of `SiftScopeCubeAcc`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopeCubeAccC {
    pub shape: SiftScopeShapeC,
    pub row_count: u64,
    pub time_min: i64,
    pub time_max: i64,
    pub time_nn: u64,
    pub time_min_cnt: u64,
    pub time_max_cnt: u64,
    pub has_time: bool,
    pub partial: bool,
    pub null_leaves: SiftMeasMaskC,
    pub leaf: *mut SiftScopeLeafAggC,
    pub dim: [SiftScopeDimC; SIFT_SCOPE_DIMS_CAP],
    pub rollup: [SiftScopeDimC; SIFT_SCOPE_ROLLUPS_CAP],
    pub dset: [*mut SiftScopeDSetC; SIFT_SCOPE_DSETS_CAP],
}

/// C-ABI mirror of `SiftScopeDayEntry`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeDayEntryC {
    pub day_id: i32,
    pub slot: u32,
    pub row_count: u64,
    pub time_min: i64,
    pub time_max: i64,
    pub time_nn: u32,
    pub time_min_cnt: u32,
    pub time_max_cnt: u32,
    pub has_time: bool,
}

/// C-ABI mirror of `SiftScopeDayTable`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopeDayTableC {
    pub n: u32,
    pub cap: u32,
    pub last: u32,
    pub unsorted: bool,
    pub shape: SiftScopeShapeC,
    pub ht: *mut u32,
    pub ht_cap: u32,
    pub bytes: usize,
    pub e: *mut SiftScopeDayEntryC,
    pub meas: *mut SiftScopeLeafAggC,
}

/// C-ABI mirror of `SiftScopeMapMeasure`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopeMapMeasureC {
    pub slot: u16,
    pub val_leaf: u16,
    pub key_leaf: u16,
    pub key: [c_char; SIFT_SCOPE_MAP_KEY_BYTES],
    pub has_bins: u8,
    pub complete: u8,
    pub bin_cut: [f64; 2],
}

/// C-ABI mirror of `SiftScopeMapMeasures`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopeMapMeasuresC {
    pub n: u16,
    pub built_n: u16,
    pub entry: [SiftScopeMapMeasureC; SIFT_SCOPE_MEAS_CAP as usize],
    pub slot_cut: [[f64; 2]; SIFT_SCOPE_MEAS_CAP as usize],
}

/// C-ABI mirror of `SiftScopeListEnum`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopeListEnumC {
    pub leaf: u16,
    pub slot: u16,
    pub val: [c_char; SIFT_SCOPE_LIST_VAL_BYTES],
}

/// C-ABI mirror of `SiftScopeListMeasure`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopeListMeasureC {
    pub parent_leaf: u16,
    pub val_leaf: u16,
    pub avg_slot: u16,
    pub cnt_slot: u16,
    pub has_bins: u8,
    pub nenums: u8,
    pub pad: [u8; 2],
    pub enum_complete_mask: u32,
    pub bin_cut: [f64; 2],
    pub enums: [SiftScopeListEnumC; SIFT_SCOPE_LIST_ENUM_MAX],
}

/// C-ABI mirror of `SiftScopeListMeasures`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopeListMeasuresC {
    pub n: u16,
    pub entry: [SiftScopeListMeasureC; SIFT_SCOPE_LIST_MAX],
}

/// C-ABI prefix mirror of `SiftScopeRows` (2360 bytes; extended by `SiftScopeRowsFullC`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopeRowsC {
    pub n: u32,
    pub member: *const i64,
    pub member_null: *const u8,
    pub time: *const i64,
    pub time_null: *const u8,
    pub dim: [*const i64; SIFT_SCOPE_DIMS_CAP],
    pub meas: [*const i64; SIFT_SCOPE_MEAS_CAP as usize],
    pub meas_null: [*const u8; SIFT_SCOPE_MEAS_CAP as usize],
    pub dset: [*const i64; SIFT_SCOPE_DSETS_CAP],
    pub dset_null: [*const u8; SIFT_SCOPE_DSETS_CAP],
    pub want_extra: u8,
    pub extra: [*const i64; 3],
    pub extra_null: [*const u8; 3],
    pub want_filter: bool,
    pub excluded: *const u8,
    pub has_need: bool,
    pub need: SiftScopeNeedMaskC,
    pub span: *const c_void,
    pub dset_filter_meas_p1: u8,
    pub dset_ovf_mask: u8,
}

#[cfg(feature = "host-pg")]
use crate::f2a_cube_ffi::api_io::{sift_scube_view, sift_scube_widen};

#[inline]
fn shape_leaf_flags(s: &SiftScopeShapeC, m: u32) -> u16 {
    let mut f = 0u16;
    if s.float_meas.to_wire().test(m) {
        f |= SIFT_SLA_FLOAT;
    }
    if s.bin_meas.to_wire().test(m) {
        f |= SIFT_SLA_BINS;
    }
    f
}

/* ---- 1. dset_filter.c ---- */

/// # Safety
/// `maps` and `lists` may be null or valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dset_filter_pick(
    maps: *const SiftScopeMapMeasuresC,
    lists: *const SiftScopeListMeasuresC,
) -> i32 {
    if !maps.is_null() {
        // SAFETY: `maps` is valid.
        let m = unsafe { &*maps };
        let n = usize::from(m.n).min(SIFT_SCOPE_MEAS_CAP as usize);
        for e in &m.entry[..n] {
            if e.has_bins != 0 {
                return i32::from(e.slot);
            }
        }
    }
    if !lists.is_null() {
        // SAFETY: `lists` is valid.
        let l = unsafe { &*lists };
        let n = usize::from(l.n).min(SIFT_SCOPE_LIST_MAX);
        for e in &l.entry[..n] {
            if e.has_bins != 0 {
                return i32::from(e.avg_slot);
            }
        }
    }
    -1
}

/// # Safety
/// `a` and `r` must be valid pointers; `row < r.n`.
#[cfg(feature = "host-pg")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dset_filter_cube_row(
    a: *mut SiftScopeCubeAccC,
    r: *const SiftScopeRowsC,
    row: u32,
) {
    if a.is_null() || r.is_null() {
        return;
    }
    // SAFETY: `a` and `r` are valid.
    let (ar, rr) = unsafe { (&*a, &*r) };
    let idx = row as usize;
    let ndsets = u32::from(ar.shape.ndsets);
    for d in 0..ndsets {
        let di = d as usize;
        if (rr.dset_ovf_mask & (1u8 << d)) != 0 {
            // SAFETY: delegates overflow mark to `sift_scube_dset_append`.
            unsafe { sift_scube_dset_append(a, d, ptr::null(), 1) };
        } else if !rr.dset[di].is_null()
            && (rr.dset_null[di].is_null()
                // SAFETY: `rr.dset_null[di]` has `r.n` entries.
                || unsafe { *rr.dset_null[di].add(idx) } == 0)
        {
            // SAFETY: `rr.dset[di]` has `r.n` entries.
            unsafe { sift_scube_dset_append(a, d, rr.dset[di].add(idx), 1) };
        } else if d == 0
            && rr.dset[0].is_null()
            && !rr.member.is_null()
            && (rr.member_null.is_null()
                // SAFETY: `rr.member_null` has `r.n` entries.
                || unsafe { *rr.member_null.add(idx) } == 0)
        {
            // SAFETY: `rr.member` has `r.n` entries.
            unsafe { sift_scube_dset_append(a, 0, rr.member.add(idx), 1) };
        } else if d == 1
            && rr.dset[1].is_null()
            && rr.dset_filter_meas_p1 > 0
            && !rr.member.is_null()
            && (rr.member_null.is_null()
                // SAFETY: `rr.member_null` has `r.n` entries.
                || unsafe { *rr.member_null.add(idx) } == 0)
        {
            let fm = usize::from(rr.dset_filter_meas_p1 - 1);
            if fm < usize::from(ar.shape.nmeas)
                && !rr.meas[fm].is_null()
                && (rr.meas_null[fm].is_null()
                    // SAFETY: `rr.meas_null[fm]` has `r.n` entries.
                    || unsafe { *rr.meas_null[fm].add(idx) } == 0)
            {
                // SAFETY: `rr.member` has `r.n` entries.
                unsafe { sift_scube_dset_append(a, 1, rr.member.add(idx), 1) };
            }
        }
    }
}

/* ---- 2. dayblock_widen.c ---- */

/// # Safety
/// `s` must be valid; `leaf` must hold `s.nmeas` writable `SiftScopeLeafAggC` entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_sday_null_leaves(
    s: *const SiftScopeShapeC,
    leaf: *mut SiftScopeLeafAggC,
    from: u32,
    rows: u64,
) {
    if s.is_null() || leaf.is_null() {
        return;
    }
    // SAFETY: `s` is valid.
    let sr = unsafe { &*s };
    for m in from..u32::from(sr.nmeas) {
        // SAFETY: `leaf` holds `sr.nmeas` entries.
        unsafe {
            ptr::write(
                leaf.add(m as usize),
                SiftScopeLeafAggC {
                    zflags: shape_leaf_flags(sr, m),
                    nnull: rows,
                    ..SiftScopeLeafAggC::default()
                },
            );
        }
    }
}

/// # Safety
/// `t` and `to` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_sday_widen(t: *mut SiftScopeDayTableC, to: *const SiftScopeShapeC) {
    if t.is_null() || to.is_null() {
        return;
    }
    // SAFETY: `t` and `to` are valid.
    let (tr, tor) = unsafe { (&mut *t, &*to) };
    let from = u32::from(tr.shape.nmeas);
    let kept = SiftMeasMask::low_bits(from);
    let grown = SiftMeasMask::low_bits(u32::from(tor.nmeas)).andnot(kept);
    let new_nmeas = usize::from(tor.nmeas);
    let bytes = (tr.cap as usize) * new_nmeas * core::mem::size_of::<SiftScopeLeafAggC>();
    // SAFETY: allocates widened leaf array in `CurrentMemoryContext`.
    let meas = unsafe { host_palloc(bytes, false) }.cast::<SiftScopeLeafAggC>();
    if meas.is_null() {
        return;
    }
    tr.shape.nmeas = tor.nmeas;
    tr.shape.float_meas = SiftMeasMaskC::from_wire(
        tr.shape
            .float_meas
            .to_wire()
            .and(kept)
            .or(tor.float_meas.to_wire().and(grown)),
    );
    tr.shape.bin_meas = SiftMeasMaskC::from_wire(
        tr.shape
            .bin_meas
            .to_wire()
            .and(kept)
            .or(tor.bin_meas.to_wire().and(grown)),
    );
    for i in 0..(tr.n as usize) {
        // SAFETY: `tr.e` holds `tr.n` entries; `slot < tr.cap`.
        unsafe {
            let entry = &*tr.e.add(i);
            let leaf = meas.add((entry.slot as usize) * new_nmeas);
            if from > 0 && !tr.meas.is_null() {
                ptr::copy_nonoverlapping(
                    tr.meas.add((entry.slot as usize) * (from as usize)),
                    leaf,
                    from as usize,
                );
            }
            sift_sday_null_leaves(&tr.shape, leaf, from, entry.row_count);
        }
    }
    // SAFETY: frees previous `tr.meas` allocated in `CurrentMemoryContext`.
    unsafe { host_pfree(tr.meas.cast()) };
    tr.meas = meas;
    tr.bytes +=
        (tr.cap as usize) * (new_nmeas - from as usize) * core::mem::size_of::<SiftScopeLeafAggC>();
}

#[cfg(feature = "host-pg")]
unsafe fn cube_leaf_at(a: &SiftScopeCubeAccC, m: u32) -> SiftScopeLeafAggC {
    let nl = a.null_leaves.to_wire();
    if !nl.any() {
        // SAFETY: `a.leaf` holds `a.shape.nmeas` entries.
        return unsafe { *a.leaf.add(m as usize) };
    }
    if !nl.test(m) {
        let slot = (m - nl.popcount_below(m)) as usize;
        // SAFETY: `slot` is the compacted index in `a.leaf`.
        return unsafe { *a.leaf.add(slot) };
    }
    SiftScopeLeafAggC {
        zflags: shape_leaf_flags(&a.shape, m),
        nnull: a.row_count,
        ..SiftScopeLeafAggC::default()
    }
}

/// # Safety
/// `dst`, `src`, `tmp`, and `wide` must be valid pointers (`wide` holds `dst.shape.nmeas` entries).
#[cfg(feature = "host-pg")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scube_align_leaves(
    dst: *mut SiftScopeCubeAccC,
    src: *const SiftScopeCubeAccC,
    tmp: *mut SiftScopeCubeAccC,
    wide: *mut SiftScopeLeafAggC,
) -> *const SiftScopeCubeAccC {
    if dst.is_null() || src.is_null() {
        return src;
    }
    // SAFETY: `dst` and `src` are valid.
    let (d, s) = unsafe { (&mut *dst, &*src) };
    if d.shape.nmeas < s.shape.nmeas {
        let mut to = d.shape;
        let grown = SiftMeasMask::low_bits(u32::from(s.shape.nmeas))
            .andnot(SiftMeasMask::low_bits(u32::from(d.shape.nmeas)));
        to.nmeas = s.shape.nmeas;
        to.float_meas = SiftMeasMaskC::from_wire(
            to.float_meas
                .to_wire()
                .or(s.shape.float_meas.to_wire().and(grown)),
        );
        to.bin_meas = SiftMeasMaskC::from_wire(
            to.bin_meas
                .to_wire()
                .or(s.shape.bin_meas.to_wire().and(grown)),
        );
        // SAFETY: widens `dst` to `to`.
        unsafe { sift_scube_widen(dst, &to) };
        src
    } else if s.shape.nmeas < d.shape.nmeas {
        let wsh = SiftScopeShapeC {
            nmeas: d.shape.nmeas,
            float_meas: d.shape.float_meas,
            bin_meas: d.shape.bin_meas,
            minmax: s.shape.minmax,
            ..SiftScopeShapeC::default()
        };
        // SAFETY: initializes `tmp` view over `wide` and fills leaves.
        unsafe {
            sift_scube_view(tmp, wsh, wide);
            let tr = &mut *tmp;
            tr.row_count = s.row_count;
            tr.has_time = s.has_time;
            tr.time_min = s.time_min;
            tr.time_max = s.time_max;
            tr.time_nn = s.time_nn;
            tr.time_min_cnt = s.time_min_cnt;
            tr.time_max_cnt = s.time_max_cnt;
            for m in 0..u32::from(s.shape.nmeas) {
                ptr::write(wide.add(m as usize), cube_leaf_at(s, m));
            }
            sift_sday_null_leaves(&wsh, wide, u32::from(s.shape.nmeas), s.row_count);
        }
        tmp
    } else {
        src
    }
}

/* ---- 3. same.c ---- */

#[cfg(feature = "host-pg")]
#[inline]
fn f8_cmp(a: f64, b: f64) -> i32 {
    if a.is_nan() {
        if b.is_nan() { 0 } else { 1 }
    } else if b.is_nan() || a < b {
        -1
    } else if a > b {
        1
    } else {
        0
    }
}

#[cfg(feature = "host-pg")]
fn rec_size(s: &SiftScopeShapeC, nk: usize) -> usize {
    let nmeas = usize::from(s.nmeas);
    let mut sz = (nk + 1) * 8 + nmeas * core::mem::size_of::<SiftScopeGroupMC>();
    if s.minmax {
        sz += nmeas * core::mem::size_of::<SiftScopeGroupExtC>();
    }
    if s.dim_bins {
        let nb = s.bin_meas.to_wire().popcount() as usize;
        sz += nb * core::mem::size_of::<SiftScopeGroupBinsC>();
    }
    sz
}

#[cfg(feature = "host-pg")]
#[inline]
unsafe fn read_pair_unaligned<T: Copy>(x: *const u8, y: *const u8, off: usize) -> (T, T) {
    // SAFETY: caller guarantees `x + off` and `y + off` hold readable `T`.
    unsafe {
        (
            ptr::read_unaligned(x.add(off).cast::<T>()),
            ptr::read_unaligned(y.add(off).cast::<T>()),
        )
    }
}

#[cfg(feature = "host-pg")]
unsafe fn group_same(
    a: *const SiftScopeCubeAccC,
    x: *const u8,
    y: *const u8,
    nk: usize,
    ignore: u32,
) -> bool {
    // SAFETY: `a` is valid.
    let ar = unsafe { &*a };
    let nmeas = usize::from(ar.shape.nmeas);
    let key_bytes = nk * 8;
    // SAFETY: `x` and `y` hold a full group record.
    let (kx, ky) = unsafe {
        (
            slice::from_raw_parts(x, key_bytes),
            slice::from_raw_parts(y, key_bytes),
        )
    };
    if kx != ky {
        return false;
    }
    // SAFETY: row count sits at offset `nk * 8`.
    let (cx, cy) = unsafe { read_pair_unaligned::<u64>(x, y, key_bytes) };
    if cx != cy {
        return false;
    }
    let m_off = (nk + 1) * 8;
    let ext_off = m_off + nmeas * core::mem::size_of::<SiftScopeGroupMC>();
    let bin_off = ext_off
        + if ar.shape.minmax {
            nmeas * core::mem::size_of::<SiftScopeGroupExtC>()
        } else {
            0
        };
    let fm = ar.shape.float_meas.to_wire();
    let bm = ar.shape.bin_meas.to_wire();
    let has_bins = ar.shape.dim_bins && bm.any();

    for m in 0..nmeas {
        let mu = m as u32;
        // SAFETY: `m < nmeas` inside group record.
        let (mx, my) = unsafe {
            read_pair_unaligned::<SiftScopeGroupMC>(
                x,
                y,
                m_off + m * core::mem::size_of::<SiftScopeGroupMC>(),
            )
        };
        if mx.nn != my.nn {
            return false;
        }
        if fm.test(mu) {
            // SAFETY: float measure uses `sum_f` variant.
            if f8_cmp(unsafe { mx.val.sum_f }, unsafe { my.val.sum_f }) != 0 {
                return false;
            }
        } else {
            // SAFETY: integer measure uses `sum` variant.
            if unsafe { mx.val.sum } != unsafe { my.val.sum } {
                return false;
            }
        }
        if ar.shape.minmax && (ignore & SIFT_SAME_EXTREMES) == 0 && mx.nn > 0 {
            // SAFETY: extrema array follows measure sums.
            let (ex, ey) = unsafe {
                read_pair_unaligned::<SiftScopeGroupExtC>(
                    x,
                    y,
                    ext_off + m * core::mem::size_of::<SiftScopeGroupExtC>(),
                )
            };
            // SAFETY: delegates comparison to `sift_scube_measure_cmp`.
            let min_cmp = unsafe { sift_scube_measure_cmp(a, mu, ex.min, ey.min) };
            // SAFETY: delegates comparison to `sift_scube_measure_cmp`.
            let max_cmp = unsafe { sift_scube_measure_cmp(a, mu, ex.max, ey.max) };
            if min_cmp != 0 || max_cmp != 0 {
                return false;
            }
        }
        if has_bins && bm.test(mu) {
            let bi = bm.popcount_below(mu) as usize;
            // SAFETY: bin array follows extrema.
            let (bx, by) = unsafe {
                read_pair_unaligned::<SiftScopeGroupBinsC>(
                    x,
                    y,
                    bin_off + bi * core::mem::size_of::<SiftScopeGroupBinsC>(),
                )
            };
            if bx.bin_n != by.bin_n {
                return false;
            }
        }
    }
    true
}

/// # Safety
/// `a` and `b` must point to valid initialized `SiftScopeCubeAccC`.
#[cfg(feature = "host-pg")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scube_same(
    a: *const SiftScopeCubeAccC,
    b: *const SiftScopeCubeAccC,
    ignore: u32,
) -> bool {
    if a.is_null() || b.is_null() {
        return a == b;
    }
    // SAFETY: `a` and `b` are valid.
    let (ar, br) = unsafe { (&*a, &*b) };
    let s = ar.shape;
    // SAFETY: `s` and `br.shape` are valid.
    if !unsafe { sift_scope_shape_equal(&s, &br.shape) }
        || ar.row_count != br.row_count
        || ((ignore & SIFT_SAME_TIME) == 0 && ar.has_time != br.has_time)
    {
        return false;
    }
    // SAFETY: sorts dim/rollup tables in place before comparison.
    unsafe {
        sift_scube_sort(a);
        sift_scube_sort(b);
    }
    if (ignore & SIFT_SAME_TIME) == 0
        && ar.has_time
        && (ar.time_min != br.time_min || ar.time_max != br.time_max)
    {
        return false;
    }
    for m in 0..usize::from(s.nmeas) {
        // SAFETY: `ar.leaf` and `br.leaf` hold `s.nmeas` entries.
        let (x, y) = unsafe { (&*ar.leaf.add(m), &*br.leaf.add(m)) };
        let has = ar.row_count > x.nnull;
        if x.nnull != y.nnull || x.sum != y.sum || f8_cmp(x.sum_f, y.sum_f) != 0 {
            return false;
        }
        if has && (ignore & SIFT_SAME_EXTREMES) == 0 {
            // SAFETY: delegates min comparison to `sift_scube_measure_cmp`.
            let min_cmp = unsafe { sift_scube_measure_cmp(a, m as u32, x.min, y.min) };
            // SAFETY: delegates max comparison to `sift_scube_measure_cmp`.
            let max_cmp = unsafe { sift_scube_measure_cmp(a, m as u32, x.max, y.max) };
            if min_cmp != 0 || max_cmp != 0 {
                return false;
            }
        }
    }
    let total_dims = usize::from(s.ndims) + usize::from(s.nrollups);
    for i in 0..total_dims {
        let (x, y) = if i < usize::from(s.ndims) {
            (&ar.dim[i], &br.dim[i])
        } else {
            let ri = i - usize::from(s.ndims);
            (&ar.rollup[ri], &br.rollup[ri])
        };
        if x.overflow != y.overflow || x.ngroups != y.ngroups {
            return false;
        }
        let nk = usize::from(x.nk);
        let rsz = rec_size(&s, nk);
        for g in 0..(x.ngroups as usize) {
            // SAFETY: `x.groups` and `y.groups` hold `ngroups * rsz` bytes.
            let (gx, gy) = unsafe {
                (
                    x.groups.cast::<u8>().add(g * rsz),
                    y.groups.cast::<u8>().add(g * rsz),
                )
            };
            // SAFETY: `gx` and `gy` point to valid group records.
            if !unsafe { group_same(a, gx, gy, nk, ignore) } {
                return false;
            }
        }
    }
    if (ignore & SIFT_SAME_DSETS) == 0 {
        for d in 0..usize::from(s.ndsets) {
            let mut nx = 0u32;
            let mut ny = 0u32;
            // SAFETY: retrieves sorted dset id arrays.
            let (ix, iy) = unsafe {
                (
                    sift_scube_dset_ids(a, d as u32, &mut nx),
                    sift_scube_dset_ids(b, d as u32, &mut ny),
                )
            };
            // SAFETY: `dset[d]` is null or valid `SiftScopeDSetC`.
            let ox = !ar.dset[d].is_null() && unsafe { (*ar.dset[d]).overflow };
            // SAFETY: `dset[d]` is null or valid `SiftScopeDSetC`.
            let oy = !br.dset[d].is_null() && unsafe { (*br.dset[d]).overflow };
            if ox != oy {
                return false;
            }
            if !ox {
                if nx != ny {
                    return false;
                }
                if nx > 0 {
                    // SAFETY: `ix` and `iy` hold `nx` readable i64s.
                    let (sx, sy) = unsafe {
                        (
                            slice::from_raw_parts(ix, nx as usize),
                            slice::from_raw_parts(iy, ny as usize),
                        )
                    };
                    if sx != sy {
                        return false;
                    }
                }
            }
        }
    }
    true
}

/// # Safety
/// `a` and `b` must point to valid initialized `SiftScopeCubeAccC`.
#[cfg(feature = "host-pg")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scube_equal(
    a: *const SiftScopeCubeAccC,
    b: *const SiftScopeCubeAccC,
) -> bool {
    // SAFETY: forwards to `sift_scube_same`.
    unsafe { sift_scube_same(a, b, 0) }
}
