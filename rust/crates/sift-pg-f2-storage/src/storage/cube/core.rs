//! C-ABI FFI exports for Format 2 scope cube helpers (`dset_filter.c`,
//! `dayblock_widen.c`, `same.c`), part 1 of 2 (with `cube_fit.rs`).

use core::ffi::{c_char, c_void};
#[cfg(feature = "host-pg")]
use core::ptr;

#[cfg(feature = "host-pg")]
use sift_f2_cube::shape::{SIFT_SLA_BINS, SIFT_SLA_FLOAT};
#[cfg(feature = "host-pg")]
use sift_f2_wire::meas_mask::SiftMeasMask;
use sift_f2_wire::meas_mask::{SIFT_SCOPE_MEAS_CAP, SIFT_SCOPE_MEAS_WORDS};

use crate::f2::consts::{
    SIFT_SCOPE_DIMS_CAP, SIFT_SCOPE_DSETS_CAP, SIFT_SCOPE_LIST_ENUM_MAX, SIFT_SCOPE_MAP_KEY_BYTES,
    SIFT_SCOPE_RDIMS_CAP, SIFT_SCOPE_ROLLUPS_CAP,
};
const SIFT_SCOPE_LIST_MAX: usize = 4;
const SIFT_SCOPE_LIST_VAL_BYTES: usize = 64;

pub use sift_f2_cube::cube_core_wire_types::{SiftCI128A8, SiftScopeDayEntryC, SiftScopeGroupBinsC};

/// C-ABI mirror of `SiftMeasMask` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftMeasMaskC {
    pub w: [u64; SIFT_SCOPE_MEAS_WORDS],
}

#[cfg(feature = "host-pg")]
impl SiftMeasMaskC {
    #[inline]
    pub const fn to_wire(self) -> SiftMeasMask {
        SiftMeasMask { w: self.w }
    }

    #[inline]
    pub const fn from_wire(m: SiftMeasMask) -> Self {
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
sift_pg_base::from_zeros!(SiftScopeShapeC);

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
sift_pg_base::from_zeros!(SiftScopeNeedMaskC);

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
sift_pg_base::from_zeros!(SiftScopeLeafAggC);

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

/// C-ABI mirror of `SiftScopeDim`.
#[repr(C)]
#[derive(Debug, Default)]
pub struct SiftScopeDimC {
    pub ngroups: u32,
    pub cap: u32,
    pub overflow: bool,
    pub nk: u8,
    pub unsorted: core::cell::Cell<bool>,
    pub ht: core::cell::Cell<*mut u16>,
    pub ht_cap: core::cell::Cell<u32>,
    pub groups: *mut c_char,
}
sift_pg_base::from_zeros!(SiftScopeDimC);

#[cfg(feature = "host-pg")]
mod dset;

#[repr(C)]
#[derive(Default, Debug)]
pub struct SiftScopeDSetC {
    n: u32,
    sorted: u32,
    cap: u32,
    ids: *mut i64,
    pub overflow: bool,
}

/// C-ABI mirror of `SiftScopeCubeAcc`.
#[repr(C)]
#[derive(Debug, Default)]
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
sift_pg_base::from_zeros!(SiftScopeCubeAccC);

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
    pub first_owned_row: u32,
    pub has_first_owners: bool,
    pub first_owners_pm: *const u8,
    pub first_owners_pos: u64,
    pub first_owners_end: u64,
}
sift_pg_base::from_zeros!(SiftScopeRowsC);

#[cfg(feature = "host-pg")]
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

pub fn sift_dset_filter_pick(maps: Option<&SiftScopeMapMeasuresC>, lists: Option<&SiftScopeListMeasuresC>) -> i32 {
    if let Some(m) = maps {
        let n = usize::from(m.n).min(SIFT_SCOPE_MEAS_CAP as usize);
        for e in &m.entry[..n] {
            if e.has_bins != 0 {
                return i32::from(e.slot);
            }
        }
    }
    if let Some(l) = lists {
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
/// The cube owns its tables and the row arrays contain `row`.
#[cfg(feature = "host-pg")]
pub unsafe fn sift_dset_filter_cube_row(
    ar: &mut SiftScopeCubeAccC,
    rr: &SiftScopeRowsC,
    row: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let idx = row as usize;
        let ndsets = u32::from(ar.shape.ndsets);
        for d in 0..ndsets {
            let di = d as usize;
            if (rr.dset_ovf_mask & (1u8 << d)) != 0 {
                ar.append_dset(di, None)?;
            } else if !rr.dset[di].is_null() && (rr.dset_null[di].is_null() || *rr.dset_null[di].add(idx) == 0) {
                ar.append_dset(di, Some(&[*rr.dset[di].add(idx)]))?;
            } else if d == 0
                && rr.dset[0].is_null()
                && !rr.member.is_null()
                && (rr.member_null.is_null() || *rr.member_null.add(idx) == 0)
            {
                ar.append_dset(0, Some(&[*rr.member.add(idx)]))?;
            } else if d == 1
                && rr.dset[1].is_null()
                && rr.dset_filter_meas_p1 > 0
                && !rr.member.is_null()
                && (rr.member_null.is_null() || *rr.member_null.add(idx) == 0)
            {
                let fm = usize::from(rr.dset_filter_meas_p1 - 1);
                if fm < usize::from(ar.shape.nmeas)
                    && !rr.meas[fm].is_null()
                    && (rr.meas_null[fm].is_null() || *rr.meas_null[fm].add(idx) == 0)
                {
                    ar.append_dset(1, Some(&[*rr.member.add(idx)]))?;
                }
            }
        }
    }
    Ok(())
}

/* ---- 2. dayblock_widen.c ---- */

/// # Safety
/// `s` must be valid; `leaf` must hold `s.nmeas` writable `SiftScopeLeafAggC` entries.
#[cfg(feature = "host-pg")]
pub unsafe fn sift_sday_null_leaves(sr: &SiftScopeShapeC, leaf: *mut SiftScopeLeafAggC, from: u32, rows: u64) {
    if leaf.is_null() {
        return;
    }
    for m in from..u32::from(sr.nmeas) {
        // SAFETY: `leaf` holds `sr.nmeas` entries.
        unsafe {
            ptr::write(
                leaf.add(m as usize),
                SiftScopeLeafAggC { zflags: shape_leaf_flags(sr, m), nnull: rows, ..SiftScopeLeafAggC::default() },
            );
        }
    }
}
