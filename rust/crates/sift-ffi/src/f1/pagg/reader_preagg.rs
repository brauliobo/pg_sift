//! C-ABI FFI export for Format 1 planner pre-aggregate spec projection
//! (`src/col/f1/reader.h`), replacing `src/col/f1/reader_preagg.c`.

use core::ffi::c_int;

use crate::f1::pagg::types::{SIFT_COL_MAX_COLS, SiftCPaggSpecC};

const SIFT_SRC_MAX_DIMS: usize = 32;
use crate::f1::consts::{SIFT_SRC_MAX_MEAS, SIFT_SRC_MAX_RDIMS};
const SIFT_SRC_MAX_ROLLUPS: usize = 8;
use crate::f1::consts::SIFT_SRC_CAL;

/// C-ABI mirror of anonymous dim struct in `SiftSrcPreagg` (`src/col/f1/src_exec.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftSrcPreaggDimC {
    pub leaf: c_int,
    pub nmeas: c_int,
    pub meas: [c_int; SIFT_SRC_MAX_MEAS],
    pub minmax: bool,
    pub ktab: bool,
    pub cal: bool,
}

/// C-ABI mirror of anonymous rollup struct in `SiftSrcPreagg` (`src/col/f1/src_exec.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftSrcPreaggRollupC {
    pub list: c_int,
    pub ndims: c_int,
    pub dim: [c_int; SIFT_SRC_MAX_RDIMS],
    pub nmeas: c_int,
    pub meas: [c_int; SIFT_SRC_MAX_MEAS],
}

/// C-ABI mirror of `SiftSrcPreagg` (`src/col/f1/src_exec.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftSrcPreaggC {
    pub aggs: bool,
    pub npres: c_int,
    pub pres: [c_int; SIFT_SRC_MAX_DIMS],
    pub dsets: [bool; SIFT_SRC_CAL as usize],
    pub hll: [bool; SIFT_SRC_CAL as usize],
    pub ndims: c_int,
    pub dim: [SiftSrcPreaggDimC; SIFT_SRC_MAX_DIMS],
    pub nrollups: c_int,
    pub rollup: [SiftSrcPreaggRollupC; SIFT_SRC_MAX_ROLLUPS],
}

/// Projects a Format 1 `SiftCPaggSpec` into planner-visible `SiftSrcPreagg`
/// (`sift_src_preagg_spec`).
///
/// # Safety
/// `spec` and `pa` must be valid pointers (`pa` pre-zeroed by caller as in C).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_src_preagg_spec(
    spec: *const SiftCPaggSpecC,
    pa: *mut SiftSrcPreaggC,
) {
    if spec.is_null() || pa.is_null() {
        return;
    }
    // SAFETY: caller guarantees valid `spec` and `pa`.
    let (sp, out) = unsafe { (&*spec, &mut *pa) };
    out.aggs = true;
    if sp.off {
        return;
    }
    out.dsets
        .copy_from_slice(&sp.dsets[..SIFT_SRC_CAL as usize]);
    for c in 0..SIFT_COL_MAX_COLS {
        if (out.npres as usize) >= SIFT_SRC_MAX_DIMS {
            break;
        }
        if sp.pres[c] {
            out.pres[out.npres as usize] = c as c_int;
            out.npres += 1;
        }
    }
    out.hll.copy_from_slice(&sp.hll[..SIFT_SRC_CAL as usize]);
    let copy_idx = |dst: &mut [c_int], src: &[i16], n: usize| {
        for (d, &s) in dst.iter_mut().zip(src.iter()).take(n) {
            *d = c_int::from(s);
        }
    };
    for d in 0..(sp.ndims.max(0) as usize).min(SIFT_SRC_MAX_DIMS) {
        let sd = &sp.dim[d];
        let dd = &mut out.dim[d];
        dd.leaf = c_int::from(sd.leaf);
        dd.nmeas = c_int::from(sd.nmeas);
        dd.minmax = sp.minmax;
        dd.cal = sd.cal;
        copy_idx(&mut dd.meas, &sd.meas, sd.nmeas as usize);
        out.ndims += 1;
    }
    for c in 0..SIFT_COL_MAX_COLS {
        let ktn = sp.ktn[c] as usize;
        if ktn == 0 {
            continue;
        }
        let mut d: isize = -1;
        let mut cal = false;
        for i in 0..(out.ndims as usize) {
            if out.dim[i].leaf == c as c_int {
                cal |= out.dim[i].cal;
                if !out.dim[i].cal {
                    d = i as isize;
                }
            }
        }
        if d < 0 && (cal || (out.ndims as usize) == SIFT_SRC_MAX_DIMS) {
            continue;
        }
        let didx = if d < 0 {
            let idx = out.ndims as usize;
            out.ndims += 1;
            out.dim[idx].leaf = c as c_int;
            out.dim[idx].nmeas = 0;
            out.dim[idx].minmax = true;
            out.dim[idx].cal = false;
            out.dim[idx].ktab = true;
            idx
        } else {
            d as usize
        };
        for m in 0..ktn {
            let l = c_int::from(sp.ktm[c][m]);
            let cur_n = out.dim[didx].nmeas as usize;
            if !out.dim[didx].meas[..cur_n].contains(&l) && cur_n < SIFT_SRC_MAX_MEAS {
                out.dim[didx].meas[cur_n] = l;
                out.dim[didx].nmeas += 1;
            }
        }
    }
    for r in 0..(sp.nrollups.max(0) as usize) {
        let dst_idx = out.nrollups as usize;
        if dst_idx >= SIFT_SRC_MAX_ROLLUPS {
            break;
        }
        let ru = &sp.rollup[r];
        let dr = &mut out.rollup[dst_idx];
        dr.list = c_int::from(ru.list);
        dr.ndims = c_int::from(ru.ndims);
        dr.nmeas = c_int::from(ru.nmeas);
        for j in 0..(ru.ndims as usize).min(SIFT_SRC_MAX_RDIMS) {
            dr.dim[j] = c_int::from(ru.dim[j]);
        }
        for m in 0..(ru.nmeas as usize).min(SIFT_SRC_MAX_MEAS) {
            dr.meas[m] = c_int::from(ru.meas[m]);
        }
        out.nrollups += 1;
    }
}
