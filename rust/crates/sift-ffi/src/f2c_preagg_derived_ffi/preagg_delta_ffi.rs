//! `ffi_guard!`-protected C-ABI exports backing:
//! - `src/col/f2/preagg/delta.c` (`sift_preagg_v2_subtract_cols`, `sift_preagg_v2_subtract`, `sift_preagg_v2_repatch`)
//! - `src/col/f2/preagg/build_read.c` (`sift_preagg_dv_granule_newly_dead`, `sift_preagg_physical_columns`)

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_preagg::delta_exec::{
    DeltaRowVals, SubtractReads, dv_granule_newly_dead, map_physical_columns, mark_subtract_cols,
    repatch_granule_cells, subtract_granule_cells,
};
use sift_f2_preagg::wire::{
    PreaggCell, PreaggDistRef, SIFT_PREAGG_MAX_DIMS, SIFT_PREAGG_MAX_DIST, SIFT_PREAGG_MAX_MEAS,
    WireLayout,
};

use crate::f2_derived_compact_ffi::preagg_types::{SiftPreaggCubeDesc, SiftPreaggDistRef};
use crate::f2_derived_compact_ffi::{SiftPartBuf, part_buf_append};
use crate::ffi_guard;
use crate::guard::{opt_slice, opt_slice_mut};

use super::preagg_ops::SiftPartDictC;

/// C-ABI mirror of `SiftStrCell` in `src/col/granule/granule.h` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftStrCellC {
    pub p: *const c_char,
    pub len: u32,
    pub isnull: bool,
    pub _pad0: [u8; 3],
}

const _: () = assert!(size_of::<SiftStrCellC>() == 16);

/// C-ABI mirror of `SiftPreaggReads` in `src/col/f2/preagg/delta.h` (48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPreaggReadsC {
    pub meas: u32,
    pub minmax: u32,
    pub float_sum: u32,
    pub dist: u32,
    pub per_fact: bool,
    pub sketches: bool,
    pub _pad0: [u8; 6],
    pub cell_dict: *const *const SiftPartDictC,
    pub prior_patch: *const c_void,
    pub peak_bytes: *mut usize,
}

const _: () = assert!(size_of::<SiftPreaggReadsC>() == 48);

/// C-ABI mirror of `RowVals` passed from `src/col/f2/preagg/delta.c`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftDeltaRowValsC {
    pub dim: [*const i64; SIFT_PREAGG_MAX_DIMS],
    pub dnull: [*const bool; SIFT_PREAGG_MAX_DIMS],
    pub dstr: [*const SiftStrCellC; SIFT_PREAGG_MAX_DIMS],
    pub dict: [*const SiftPartDictC; SIFT_PREAGG_MAX_DIMS],
    pub ival: [*const i64; SIFT_PREAGG_MAX_MEAS],
    pub fval: [*const f64; SIFT_PREAGG_MAX_MEAS],
    pub mnull: [*const bool; SIFT_PREAGG_MAX_MEAS],
    pub dist: [*const i64; SIFT_PREAGG_MAX_DIST],
    pub distnull: [*const bool; SIFT_PREAGG_MAX_DIST],
    pub enum_str: *const SiftStrCellC,
}

/// Host callback type for reading unpatched distinct bytes via `SIFT_HOST_TRY`.
pub type DistReadTryFn = unsafe extern "C" fn(
    ctx: *mut c_void,
    dref: *const SiftPreaggDistRef,
    out_ptr: *mut *const u8,
    out_need_free: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus;

pub type DistFreeFn = unsafe extern "C" fn(ptr: *mut c_void);

unsafe fn str_cells_to_vec<'a>(
    ptr: *const SiftStrCellC,
    n: usize,
) -> Option<Vec<Option<&'a [u8]>>> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: `ptr` holds `n` valid `SiftStrCellC` entries.
    let sl = unsafe { opt_slice(ptr, n) };
    let mut out = Vec::with_capacity(n);
    for sc in sl {
        if sc.isnull {
            out.push(None);
        } else {
            // SAFETY: `sc.p` holds `sc.len` readable bytes when non-null.
            out.push(Some(unsafe {
                opt_slice(sc.p.cast::<u8>(), sc.len as usize)
            }));
        }
    }
    Some(out)
}

unsafe fn part_dict_to_vec<'a>(ptr: *const SiftPartDictC) -> Option<Vec<&'a [u8]>> {
    // SAFETY: `ptr` is null or valid `SiftPartDictC`.
    let d = unsafe { ptr.as_ref() }?;
    let n = d.n as usize;
    if n == 0 || d.off.is_null() {
        return Some(Vec::new());
    }
    // SAFETY: `d.off` holds `n + 1` offsets and `d.bytes` covers `offs[n]` bytes.
    unsafe {
        let offs = opt_slice(d.off.cast_const(), n + 1);
        let bytes = opt_slice(d.bytes.cast::<u8>().cast_const(), offs[n] as usize);
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            let s = (offs[i] as usize).min(bytes.len());
            let e = (offs[i + 1] as usize).min(bytes.len());
            out.push(&bytes[s..e]);
        }
        Some(out)
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn build_row_vals<'a>(
    rv: &SiftDeltaRowValsC,
    nrows: usize,
    nerows: usize,
    edim: &[bool; SIFT_PREAGG_MAX_DIMS],
    emeas: &[bool; SIFT_PREAGG_MAX_MEAS],
    edist: [bool; SIFT_PREAGG_MAX_DIST],
    eenum: bool,
) -> DeltaRowVals<'a> {
    let mut dim_i64 = [None; SIFT_PREAGG_MAX_DIMS];
    let mut dim_null = [None; SIFT_PREAGG_MAX_DIMS];
    let mut dim_str: [Option<Vec<Option<&'a [u8]>>>; SIFT_PREAGG_MAX_DIMS] =
        core::array::from_fn(|_| None);
    let mut dict: [Option<Vec<&'a [u8]>>; SIFT_PREAGG_MAX_DIMS] = core::array::from_fn(|_| None);
    for d in 0..SIFT_PREAGG_MAX_DIMS {
        let n = if edim[d] { nerows } else { nrows };
        // SAFETY: non-null pointers cover `n` entries.
        unsafe {
            dim_i64[d] = (!rv.dim[d].is_null()).then(|| opt_slice(rv.dim[d], n));
            dim_null[d] = (!rv.dnull[d].is_null()).then(|| opt_slice(rv.dnull[d], n));
            dim_str[d] = str_cells_to_vec(rv.dstr[d], n);
            dict[d] = part_dict_to_vec(rv.dict[d]);
        }
    }
    let mut meas_i64 = [None; SIFT_PREAGG_MAX_MEAS];
    let mut meas_f64 = [None; SIFT_PREAGG_MAX_MEAS];
    let mut meas_null = [None; SIFT_PREAGG_MAX_MEAS];
    for m in 0..SIFT_PREAGG_MAX_MEAS {
        let n = if emeas[m] { nerows } else { nrows };
        // SAFETY: non-null pointers cover `n` entries.
        unsafe {
            meas_i64[m] = (!rv.ival[m].is_null()).then(|| opt_slice(rv.ival[m], n));
            meas_f64[m] = (!rv.fval[m].is_null()).then(|| opt_slice(rv.fval[m], n));
            meas_null[m] = (!rv.mnull[m].is_null()).then(|| opt_slice(rv.mnull[m], n));
        }
    }
    let mut dist_i64 = [None; SIFT_PREAGG_MAX_DIST];
    let mut dist_null = [None; SIFT_PREAGG_MAX_DIST];
    for d in 0..SIFT_PREAGG_MAX_DIST {
        let n = if edist[d] { nerows } else { nrows };
        // SAFETY: non-null pointers cover `n` entries.
        unsafe {
            dist_i64[d] = (!rv.dist[d].is_null()).then(|| opt_slice(rv.dist[d], n));
            dist_null[d] = (!rv.distnull[d].is_null()).then(|| opt_slice(rv.distnull[d], n));
        }
    }
    let en = if eenum { nerows } else { nrows };
    // SAFETY: `rv.enum_str` is null or covers `en` entries.
    let enum_str = unsafe { str_cells_to_vec(rv.enum_str, en) };
    DeltaRowVals {
        dim_i64,
        dim_null,
        dim_str,
        dict,
        meas_i64,
        meas_f64,
        meas_null,
        dist_i64,
        dist_null,
        enum_str,
    }
}

fn decode_aos_cells(
    r_cd: &sift_f2_preagg::wire::PreaggCubeDesc,
    cells_sl: &[u8],
    nc: usize,
) -> Result<Vec<PreaggCell>, sift_host::SiftError> {
    let csize = r_cd.cell_size();
    let mut cells = Vec::with_capacity(nc);
    for i in 0..nc {
        cells.push(PreaggCell::decode_aos(
            r_cd,
            WireLayout::LegacyRc8,
            &cells_sl[i * csize..(i + 1) * csize],
        )?);
    }
    Ok(cells)
}

fn encode_aos_cells(
    r_cd: &sift_f2_preagg::wire::PreaggCubeDesc,
    cells: &[PreaggCell],
    cells_sl: &mut [u8],
) -> bool {
    let mut enc = Vec::with_capacity(cells_sl.len());
    for c in cells {
        c.encode_aos_into(r_cd, WireLayout::LegacyRc8, &mut enc);
    }
    if enc.len() != cells_sl.len() {
        return false;
    }
    cells_sl.copy_from_slice(&enc);
    true
}

/// Marks `want[..ncols]` for columns read by `sift_preagg_v2_subtract`.
///
/// # Safety
/// `cd`, `reads`, `want[..ncols]`, and `err` must be valid.
pub unsafe extern "C" fn sift_rs_preagg_v2_subtract_cols(
    cd: *const SiftPreaggCubeDesc,
    reads: *const SiftPreaggReadsC,
    want: *mut bool,
    ncols: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: pointers and slice are valid per caller contract.
        let (c_cd, rd, w_sl) =
            unsafe { (&*cd, &*reads, opt_slice_mut(want, ncols.max(0) as usize)) };
        let r_cd = c_cd.to_rust();
        let sr = SubtractReads {
            meas: rd.meas,
            minmax: rd.minmax,
            float_sum: rd.float_sum,
            dist: rd.dist,
            per_fact: rd.per_fact,
            sketches: rd.sketches,
        };
        mark_subtract_cols(&r_cd, &sr, w_sl);
        Ok(())
    })
}

/// Executes full in-memory row subtraction on `cells[..ncells]` (`sift_preagg_v2_subtract`).
///
/// # Safety
/// All pointers/slices must be valid per caller contract; `dist_read` wraps PG I/O in `SIFT_HOST_TRY`.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_preagg_v2_subtract_exec(
    cd: *const SiftPreaggCubeDesc,
    cells_raw: *mut u8,
    ncells: u32,
    dist_base: u32,
    out_patch_dist: *mut SiftPartBuf,
    rv_c: *const SiftDeltaRowValsC,
    rows: *const u16,
    nrows: u16,
    nerows: u32,
    elem_offsets: *const u32,
    elem_offsets_len: u32,
    edim: *const bool,
    emeas: *const bool,
    edist: *const bool,
    eenum: bool,
    reads: *const SiftPreaggReadsC,
    dist_read: Option<DistReadTryFn>,
    dist_free: Option<DistFreeFn>,
    dist_ctx: *mut c_void,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: pointers and slices are valid per caller contract.
        let (c_cd, rv_ref, rd_ref, ok_p) = unsafe { (&*cd, &*rv_c, &*reads, &mut *out_ok) };
        *ok_p = false;
        let r_cd = c_cd.to_rust();
        let csize = r_cd.cell_size();
        let nc = ncells as usize;
        // SAFETY: `cells_raw` covers `nc * csize` bytes; arrays match fixed MAX sizes.
        let (cells_sl, row_sl, eo_opt, edim_a, emeas_a, edist_a) = unsafe {
            let mut ea = [false; SIFT_PREAGG_MAX_DIMS];
            let mut ma = [false; SIFT_PREAGG_MAX_MEAS];
            let mut da = [false; SIFT_PREAGG_MAX_DIST];
            ea.copy_from_slice(opt_slice(edim, SIFT_PREAGG_MAX_DIMS));
            ma.copy_from_slice(opt_slice(emeas, SIFT_PREAGG_MAX_MEAS));
            da.copy_from_slice(opt_slice(edist, SIFT_PREAGG_MAX_DIST));
            let eo = (!elem_offsets.is_null() && elem_offsets_len > 0)
                .then(|| opt_slice(elem_offsets, elem_offsets_len as usize));
            (
                opt_slice_mut(cells_raw, nc * csize),
                opt_slice(rows, usize::from(nrows)),
                eo,
                ea,
                ma,
                da,
            )
        };
        let mut cells = decode_aos_cells(&r_cd, cells_sl, nc)?;
        // SAFETY: `rv_ref` arrays cover `nrows` / `nerows` entries.
        let rv = unsafe {
            build_row_vals(
                rv_ref,
                usize::from(nrows),
                nerows as usize,
                &edim_a,
                &emeas_a,
                edist_a,
                eenum,
            )
        };
        let sr = SubtractReads {
            meas: rd_ref.meas,
            minmax: rd_ref.minmax,
            float_sum: rd_ref.float_sum,
            dist: rd_ref.dist,
            per_fact: rd_ref.per_fact,
            sketches: rd_ref.sketches,
        };
        let mut host_err: Option<(SiftStatus, SiftErrBuf)> = None;
        let out_dist = subtract_granule_cells(
            &r_cd,
            &mut cells,
            &rv,
            row_sl,
            eo_opt,
            &edim_a,
            &emeas_a,
            edist_a,
            eenum,
            &sr,
            dist_base,
            |dref: PreaggDistRef| {
                let read_fn = dist_read?;
                let cref = SiftPreaggDistRef {
                    off: dref.off,
                    len: dref.len,
                    mode: dref.mode,
                    count: dref.count,
                };
                let mut ptr: *const u8 = core::ptr::null();
                let mut need_free = false;
                let mut eb = SiftErrBuf::zeroed();
                // SAFETY: `read_fn` is wrapped in `SIFT_HOST_TRY` on the C side.
                let st = unsafe { read_fn(dist_ctx, &cref, &mut ptr, &mut need_free, &mut eb) };
                if st != SiftStatus::Ok {
                    host_err = Some((st, eb));
                    return None;
                }
                // SAFETY: `ptr` holds `dref.len` readable bytes when non-null.
                let vec = unsafe { opt_slice(ptr, usize::from(dref.len)) }.to_vec();
                if need_free
                    && !ptr.is_null()
                    && let Some(ff) = dist_free
                {
                    // SAFETY: frees buffer allocated by `read_fn`.
                    unsafe { ff(ptr.cast_mut().cast::<c_void>()) };
                }
                Some(vec)
            },
        );
        if let Some((st, eb)) = host_err {
            return Err(crate::guard::err_from_buf(st, &eb));
        }
        let Some(new_dist) = out_dist else {
            return Ok(());
        };
        if !new_dist.is_empty() {
            // SAFETY: `out_patch_dist` is valid and writable.
            if !unsafe { part_buf_append(&mut *out_patch_dist, &new_dist) } {
                return Ok(());
            }
        }
        if encode_aos_cells(&r_cd, &cells, cells_sl) {
            *ok_p = true;
        }
        Ok(())
    })
}

/// Applies integer measure repatching on `cells[..ncells]` (`sift_preagg_v2_repatch`).
///
/// # Safety
/// All pointers and slices must be valid per caller contract.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_preagg_v2_repatch_exec(
    cd: *const SiftPreaggCubeDesc,
    cells_raw: *mut u8,
    ncells: u32,
    rv_c: *const SiftDeltaRowValsC,
    m: c_int,
    values: *const i64,
    isnull: *const bool,
    nrows: u16,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: pointers are valid per caller contract.
        let (c_cd, rv_ref, ok_p) = unsafe { (&*cd, &*rv_c, &mut *out_ok) };
        *ok_p = false;
        let r_cd = c_cd.to_rust();
        let csize = r_cd.cell_size();
        let nc = ncells as usize;
        let nr = usize::from(nrows);
        // SAFETY: slices cover caller-provided lengths.
        let (cells_sl, val_sl, null_sl) = unsafe {
            (
                opt_slice_mut(cells_raw, nc * csize),
                opt_slice(values, nr),
                opt_slice(isnull, nr),
            )
        };
        let mut cells = decode_aos_cells(&r_cd, cells_sl, nc)?;
        let z_dim = [false; SIFT_PREAGG_MAX_DIMS];
        let z_meas = [false; SIFT_PREAGG_MAX_MEAS];
        let z_dist = [false; SIFT_PREAGG_MAX_DIST];
        // SAFETY: `rv_ref` arrays cover `nr` entries.
        let rv = unsafe { build_row_vals(rv_ref, nr, 0, &z_dim, &z_meas, z_dist, false) };
        if !repatch_granule_cells(&r_cd, &mut cells, &rv, m.max(0) as usize, val_sl, null_sl) {
            return Ok(());
        }
        if encode_aos_cells(&r_cd, &cells, cells_sl) {
            *ok_p = true;
        }
        Ok(())
    })
}

/// Computes newly-dead row ordinals (`cur \ prior`) for one granule (`build_read.c`).
///
/// # Safety
/// Slices match caller counts; `diff_buf` covers `dead_max` entries; outputs writable.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_preagg_dv_granule_newly_dead(
    prior_rows: *const u16,
    nprior: c_int,
    cur_rows: *const u16,
    ncur: c_int,
    nrows: u16,
    dead_max: c_int,
    dead_pct: u32,
    diff_buf: *mut u16,
    ndiff_out: *mut u16,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let dmax = dead_max.max(0) as usize;
        // SAFETY: slices cover caller counts; outputs writable.
        let (pr, cr, dst, nd, ok_p) = unsafe {
            (
                opt_slice(prior_rows, nprior.max(0) as usize),
                opt_slice(cur_rows, ncur.max(0) as usize),
                opt_slice_mut(diff_buf, dmax),
                &mut *ndiff_out,
                &mut *out_ok,
            )
        };
        *nd = 0;
        *ok_p = false;
        if let Some(diff) = dv_granule_newly_dead(pr, cr, nrows, dmax, dead_pct) {
            let n = diff.len().min(dst.len());
            dst[..n].copy_from_slice(&diff[..n]);
            *nd = n as u16;
            *ok_p = true;
        }
        Ok(())
    })
}

/// Maps logical `want[..ncols]` to physical `phys_want[..part_ncols]` (`build_read.c`).
///
/// # Safety
/// Slices match caller counts; `remap` is null or covers `ncols` entries.
pub unsafe extern "C" fn sift_rs_preagg_physical_columns(
    want: *const bool,
    ncols: c_int,
    remap: *const i16,
    part_ncols: c_int,
    phys_want: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let nc = ncols.max(0) as usize;
        let pnc = part_ncols.max(0) as usize;
        // SAFETY: slices cover caller counts.
        let (w_sl, rm_opt, pw_sl) = unsafe {
            (
                opt_slice(want, nc),
                (!remap.is_null()).then(|| opt_slice(remap, nc)),
                opt_slice_mut(phys_want, pnc),
            )
        };
        let mapped = map_physical_columns(w_sl, rm_opt, pnc);
        pw_sl.copy_from_slice(&mapped);
        Ok(())
    })
}
