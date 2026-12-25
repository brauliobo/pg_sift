//! `ffi_guard!`-protected C-ABI exports backing:
//! - `src/col/f2/preagg/v2.c` (`sift_preagg_v2_cube_granule` & `SiftPreaggStream`)
//! - `src/col/f2/preagg/image.c` (`SiftPreaggImage` provisional image dictionaries)

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_preagg::fold::{
    FoldCol, FoldCubeOpts, FoldDict, StreamFoldState, StreamFoldStep, fold_cube_granule,
    is_fact_rollup,
};
use sift_f2_preagg::image::{PreaggImageSet, dict_find_sorted, strip_pg_varlena};
use sift_f2_preagg::wire::{PreaggCubeDesc, PreaggSketchSpec};

use crate::c_host::CAbiHost;
use crate::f2_derived_compact_ffi::preagg_types::SiftPreaggCubeDesc;
use crate::f2_derived_compact_ffi::{SiftPartBuf, host_alloc_bytes, part_buf_append};
use crate::ffi_guard;
use crate::guard::{opt_slice, opt_slice_mut};
use crate::r3_f2_pc_ffi::preagg_v2_stage::CPreaggBudget;

use super::preagg_distinct::SiftDictEnc;
use super::preagg_plan::{SiftColIn, SiftPreaggPlan};
use super::preagg_soa_pack::SiftPreaggSketchSpec;

#[inline]
pub(super) fn c_cube_to_rust(c: &SiftPreaggCubeDesc) -> PreaggCubeDesc {
    PreaggCubeDesc {
        ndims: c.ndims,
        nmeasures: c.nmeasures,
        ndistinct: c.ndistinct,
        nsketches: c.nsketches,
        flags: c.flags,
        bin_meas: c.bin_meas,
        enum_leaf: c.enum_leaf,
        max_groups_per_gran: c.max_groups_per_gran,
        bin_cut: c.bin_cut,
        dim_leaf: c.dim_leaf,
        dim_kind: c.dim_kind,
        meas_leaf: c.meas_leaf,
        meas_kind: c.meas_kind,
        dist_leaf: c.dist_leaf,
        gran_dir_off: c.gran_dir_off,
        cells_off: c.cells_off,
    }
}

#[inline]
fn c_sketch_to_rust(s: SiftPreaggSketchSpec) -> PreaggSketchSpec {
    PreaggSketchSpec {
        leaf: s.leaf,
        kind: s.kind,
        k: s.k,
        pad: s.pad,
    }
}

#[inline]
fn plan_packed_distinct(plan: &SiftPreaggPlan) -> bool {
    plan.packed_distinct
}

#[inline]
fn plan_extrema_counts(plan: &SiftPreaggPlan) -> bool {
    plan.extrema_counts
}

#[inline]
fn plan_keep_rollups(plan: &SiftPreaggPlan) -> u64 {
    plan.keep_rollups
}

/// Builds safe borrowed `FoldDict` slices from a C `const SiftDictEnc *const *dicts` array.
///
/// # Safety
/// `dicts` (if non-null) must hold `ncols` nullable pointers to valid `SiftDictEnc` structs.
unsafe fn borrow_dicts<'a>(
    dicts: *const *const SiftDictEnc,
    ncols: usize,
) -> Vec<Option<Vec<&'a [u8]>>> {
    if dicts.is_null() || ncols == 0 {
        return vec![None; ncols];
    }
    // SAFETY: caller guarantees `dicts` covers `ncols` nullable pointers.
    let ptrs = unsafe { opt_slice(dicts, ncols) };
    ptrs.iter()
        .map(|&dp| {
            if dp.is_null() {
                return None;
            }
            // SAFETY: non-null `dp` points to a valid `SiftDictEnc`.
            let d = unsafe { &*dp };
            let n = d.n as usize;
            if n == 0 || d.p.is_null() || d.len.is_null() {
                return Some(Vec::new());
            }
            // SAFETY: `d.p` covers `n` entries.
            let ps = unsafe { opt_slice(d.p.cast_const(), n) };
            // SAFETY: `d.len` covers `n` entries.
            let ls = unsafe { opt_slice(d.len.cast_const(), n) };
            let mut entries = Vec::with_capacity(n);
            for i in 0..n {
                let len = ls[i] as usize;
                let bytes = if len == 0 || ps[i].is_null() {
                    &[][..]
                } else {
                    // SAFETY: `ps[i]` covers `len` readable bytes.
                    unsafe { opt_slice(ps[i].cast::<u8>(), len) }
                };
                entries.push(bytes);
            }
            Some(entries)
        })
        .collect()
}

/// Builds safe borrowed `FoldCol` descriptors from C `const SiftColIn *cols`.
///
/// # Safety
/// `cols` must hold `ncols` valid `SiftColIn` structs for `nrows` rows.
unsafe fn borrow_cols<'a>(cols: *const SiftColIn, ncols: usize, nrows: usize) -> Vec<FoldCol<'a>> {
    if cols.is_null() || ncols == 0 {
        return Vec::new();
    }
    // SAFETY: caller guarantees `cols` covers `ncols` entries.
    let cslice = unsafe { opt_slice(cols, ncols) };
    let mut out = Vec::with_capacity(ncols);
    for c in cslice {
        let col_n = if c.group1 == 0 {
            nrows
        } else {
            let pidx = usize::from(c.group1 - 1);
            if pidx < ncols && !cslice[pidx].eoff.is_null() {
                // SAFETY: parent column's `eoff` holds `nrows + 1` offsets.
                let peoff = unsafe { opt_slice(cslice[pidx].eoff, nrows + 1) };
                (peoff[nrows] - peoff[0]) as usize
            } else {
                0
            }
        };
        // SAFETY: each non-null pointer in `c` covers `col_n` (or `nrows + 1` for `eoff`) items.
        let (i_sl, f_sl, s_vec, isnull_sl, tag_sl, eoff_sl, dcode_sl) = unsafe {
            let i_sl = if c.i.is_null() {
                &[][..]
            } else {
                opt_slice(c.i, col_n)
            };
            let f_sl = if c.f.is_null() {
                &[][..]
            } else {
                opt_slice(c.f, col_n)
            };
            let isnull_sl = (!c.isnull.is_null()).then(|| opt_slice(c.isnull, col_n));
            let tag_sl = (!c.tag.is_null()).then(|| opt_slice(c.tag, col_n));
            let eoff_sl = (!c.eoff.is_null()).then(|| opt_slice(c.eoff, nrows + 1));
            let dcode_sl = (!c.dcode.is_null()).then(|| opt_slice(c.dcode, col_n));
            let s_vec = if !c.s.is_null() && !c.slen.is_null() {
                let ps = opt_slice(c.s, col_n);
                let ls = opt_slice(c.slen, col_n);
                let mut sv = Vec::with_capacity(col_n);
                for r in 0..col_n {
                    let is_n = isnull_sl.is_some_and(|n| n[r]);
                    let len = if is_n { 0 } else { ls[r] as usize };
                    let b = if len == 0 || ps[r].is_null() {
                        &[][..]
                    } else {
                        opt_slice(ps[r].cast::<u8>(), len)
                    };
                    sv.push(b);
                }
                Some(sv)
            } else {
                None
            };
            (i_sl, f_sl, s_vec, isnull_sl, tag_sl, eoff_sl, dcode_sl)
        };
        out.push(FoldCol {
            kind: c.kind,
            scale: c.scale,
            group1: c.group1,
            i: i_sl,
            f: f_sl,
            s: s_vec,
            isnull: isnull_sl,
            tag: tag_sl,
            eoff: eoff_sl,
            dcode: dcode_sl,
        });
    }
    out
}

/// Folds one granule for a single cube (`sift_preagg_v2_cube_granule` in `v2.c`).
///
/// # Safety
/// All non-null pointers must be valid per C caller contract.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_preagg_v2_cube_granule(
    cd: *const SiftPreaggCubeDesc,
    sketches: *const SiftPreaggSketchSpec,
    cols: *const SiftColIn,
    ncols: c_int,
    nrows: c_int,
    dicts: *const *const SiftDictEnc,
    selected: *const bool,
    plan: *const SiftPreaggPlan,
    budget: *mut CPreaggBudget,
    nan_next: *const u8,
    cells: *mut SiftPartBuf,
    dist: *mut SiftPartBuf,
    ncells_out: *mut u32,
    cflags_out: *mut u8,
    probes_out: *mut u64,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller guarantees valid `cd`, `plan`, `budget`, `cells`, `dist`, and outs.
        let (cd_r, sk_r, cols_r, dict_storage, sel_opt, opts, unfolded, slack, dist_base) = unsafe {
            let cd_ref = &*cd;
            let plan_ref = &*plan;
            let bud_ref = &*budget;
            let nc = ncols.max(0) as usize;
            let nr = nrows.max(0) as usize;
            let cd_r = c_cube_to_rust(cd_ref);
            let nsk = usize::from(cd_r.nsketches);
            let sk_r: Vec<PreaggSketchSpec> = if nsk > 0 && !sketches.is_null() {
                opt_slice(sketches, nsk)
                    .iter()
                    .copied()
                    .map(c_sketch_to_rust)
                    .collect()
            } else {
                Vec::new()
            };
            let plan_ncubes = plan_ref.ncubes.max(0) as usize;
            let plan_cubes: Vec<PreaggCubeDesc> = plan_ref.cube[..plan_ncubes]
                .iter()
                .map(c_cube_to_rust)
                .collect();
            let base_ptr = plan_ref.cube.as_ptr();
            let keep_rollup = if cd >= base_ptr && cd < base_ptr.add(plan_ncubes) {
                let k = cd.offset_from(base_ptr) as u64;
                ((plan_keep_rollups(plan_ref) >> k) & 1) != 0
            } else {
                false
            };
            let mut nn = [0u8; 4];
            if !nan_next.is_null() {
                nn.copy_from_slice(opt_slice(nan_next, 4));
            }
            let opts = FoldCubeOpts {
                packed_distinct: plan_packed_distinct(plan_ref),
                extrema_counts: plan_extrema_counts(plan_ref),
                fact_rollup: is_fact_rollup(&plan_cubes, &cd_r),
                keep_rollup,
                nan_next: nn,
            };
            let cols_r = borrow_cols(cols, nc, nr);
            let dict_storage = borrow_dicts(dicts, nc);
            let sel_opt = (!selected.is_null()).then(|| opt_slice(selected, nr));
            let dist_base = (*dist).len as u32;
            (
                cd_r,
                sk_r,
                cols_r,
                dict_storage,
                sel_opt,
                opts,
                bud_ref.unfolded,
                bud_ref.slack,
                dist_base,
            )
        };
        let dict_views: Vec<Option<FoldDict<'_>>> = dict_storage
            .iter()
            .map(|o| o.as_deref().map(|entries| FoldDict { entries }))
            .collect();
        let mut unfolded_mut = unfolded;
        let mut cells_bytes = Vec::new();
        let mut dist_bytes = Vec::new();
        let mut probes = 0u64;
        let res = fold_cube_granule(
            &CAbiHost,
            &cd_r,
            &sk_r,
            &cols_r,
            nrows.max(0) as usize,
            &dict_views,
            sel_opt,
            opts,
            &mut unfolded_mut,
            slack,
            &mut cells_bytes,
            &mut dist_bytes,
            dist_base,
            &mut probes,
        );
        // SAFETY: `budget`, `cells`, `dist`, `ncells_out`, `cflags_out`, `probes_out`, `ok_out` are valid.
        unsafe {
            (*budget).unfolded = unfolded_mut;
            if !probes_out.is_null() {
                *probes_out = probes;
            }
            if let Some((nc, cf)) = res {
                if !cells_bytes.is_empty() && !part_buf_append(&mut *cells, &cells_bytes) {
                    *ok_out = false;
                    return Ok(());
                }
                if !dist_bytes.is_empty() && !part_buf_append(&mut *dist, &dist_bytes) {
                    *ok_out = false;
                    return Ok(());
                }
                *ncells_out = nc;
                *cflags_out |= cf;
                *ok_out = true;
            } else {
                *ok_out = false;
            }
        }
        Ok(())
    })
}

/// Allocates a new Rust `StreamFoldState` handle for `SiftPreaggStream`.
///
/// # Safety
/// `plan`, `nan_next`, `out_handle`, and `err` must be valid.
pub unsafe extern "C" fn sift_rs_preagg_stream_new(
    plan: *const SiftPreaggPlan,
    nan_next: *const u8,
    out_handle: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `plan` and `nan_next` are readable.
        let state = unsafe {
            let p = &*plan;
            let ncubes = p.ncubes.max(0) as usize;
            let cubes: Vec<PreaggCubeDesc> = p.cube[..ncubes].iter().map(c_cube_to_rust).collect();
            let sketches: Vec<Vec<PreaggSketchSpec>> = (0..ncubes)
                .map(|k| {
                    let nsk = usize::from(cubes[k].nsketches);
                    p.sketches[k][..nsk]
                        .iter()
                        .copied()
                        .map(c_sketch_to_rust)
                        .collect()
                })
                .collect();
            let mut nn = [0u8; 4];
            if !nan_next.is_null() {
                nn.copy_from_slice(opt_slice(nan_next, 4));
            }
            StreamFoldState::new(
                &cubes,
                &sketches,
                p.ncols.max(0) as usize,
                plan_packed_distinct(p),
                plan_extrema_counts(p),
                plan_keep_rollups(p),
                nn,
            )
        };
        let boxed = Box::into_raw(Box::new(state)).cast::<c_void>();
        // SAFETY: `out_handle` is writable.
        unsafe {
            *out_handle = boxed;
        }
        Ok(())
    })
}

/// Drops a `StreamFoldState` handle allocated by `sift_rs_preagg_stream_new`.
///
/// # Safety
/// `handle` must be null or a live handle returned by `sift_rs_preagg_stream_new`.
pub unsafe extern "C" fn sift_rs_preagg_stream_free(handle: *mut c_void) {
    if !handle.is_null() {
        // SAFETY: `handle` was allocated by `Box::into_raw` in `sift_rs_preagg_stream_new`.
        unsafe {
            drop(Box::from_raw(handle.cast::<StreamFoldState>()));
        }
    }
}

unsafe fn with_stream_inputs<R>(
    cols: *const SiftColIn,
    ncols: c_int,
    nrows: c_int,
    dicts: *const *const SiftDictEnc,
    selected: *const bool,
    f: impl FnOnce(&[FoldCol<'_>], &[Option<FoldDict<'_>>], Option<&[bool]>, usize) -> R,
) -> R {
    let nc = ncols.max(0) as usize;
    let nr = nrows.max(0) as usize;
    // SAFETY: caller guarantees `cols`, `dicts`, `selected` cover `nc`/`nr`.
    let (cols_r, dict_storage, sel_opt) = unsafe {
        (
            borrow_cols(cols, nc, nr),
            borrow_dicts(dicts, nc),
            (!selected.is_null()).then(|| opt_slice(selected, nr)),
        )
    };
    let dict_views: Vec<Option<FoldDict<'_>>> = dict_storage
        .iter()
        .map(|o| o.as_deref().map(|entries| FoldDict { entries }))
        .collect();
    f(&cols_r, &dict_views, sel_opt, nr)
}

/// Begins a granule on `StreamFoldState` (`cube_begin` + `member_rows`).
///
/// # Safety
/// All pointers must be valid per C caller contract.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_preagg_stream_begin_granule(
    handle: *mut c_void,
    cols: *const SiftColIn,
    ncols: c_int,
    nrows: c_int,
    dicts: *const *const SiftDictEnc,
    selected: *const bool,
    member_rows_out: *mut u64,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `handle`, `cols`, `dicts`, `selected` are valid for this call.
        unsafe {
            let st = &mut *handle.cast::<StreamFoldState>();
            let ok = with_stream_inputs(cols, ncols, nrows, dicts, selected, |cr, dv, sel, nr| {
                st.begin_granule(cr, nr, dv, sel)
            });
            if !member_rows_out.is_null() {
                *member_rows_out = st.member_rows;
            }
            *ok_out = ok;
        }
        Ok(())
    })
}

/// Folds rows `[start_row, nrows)` into `StreamFoldState`.
/// Sets `*status_out`: 0 = Done, 1 = NeedSpill (`*next_row_out`), 2 = ExceededCap.
///
/// # Safety
/// All pointers must be valid per C caller contract.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_preagg_stream_fold_rows(
    handle: *mut c_void,
    cols: *const SiftColIn,
    ncols: c_int,
    start_row: c_int,
    nrows: c_int,
    dicts: *const *const SiftDictEnc,
    selected: *const bool,
    cap: u64,
    can_spill: bool,
    rows_out: *mut u64,
    next_row_out: *mut c_int,
    status_out: *mut c_int,
    probes_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `handle`, `cols`, `dicts`, `selected`, and output pointers are valid.
        unsafe {
            let st = &mut *handle.cast::<StreamFoldState>();
            let sr = start_row.max(0) as usize;
            let step =
                with_stream_inputs(cols, ncols, nrows, dicts, selected, |cr, dv, sel, nr| {
                    st.fold_granule_rows(&CAbiHost, cr, dv, sr, nr, sel, cap, can_spill)
                });
            if !probes_out.is_null() {
                *probes_out = st.take_probes();
            }
            if !rows_out.is_null() {
                *rows_out = st.rows;
            }
            match step {
                StreamFoldStep::Done => {
                    *next_row_out = nrows;
                    *status_out = 0;
                }
                StreamFoldStep::NeedSpill { next_row } => {
                    *next_row_out = next_row as c_int;
                    *status_out = 1;
                }
                StreamFoldStep::ExceededCap => {
                    *next_row_out = start_row;
                    *status_out = 2;
                }
            }
        }
        Ok(())
    })
}

/// Runs `cube_end` across all cubes of `StreamFoldState`.
///
/// # Safety
/// `handle`, `ok_out`, and `err` must be valid.
pub unsafe extern "C" fn sift_rs_preagg_stream_end_granule(
    handle: *mut c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `handle` and `ok_out` are valid.
        unsafe {
            let st = &mut *handle.cast::<StreamFoldState>();
            *ok_out = st.end_granule();
        }
        Ok(())
    })
}

/// Emits the active run of `StreamFoldState` into per-cube `SiftPartBuf`s + `dist`,
/// updates cumulative `cube_elems_out`, and optionally resets the active run.
///
/// # Safety
/// All pointers must cover `ncubes` elements (or valid structs).
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_preagg_stream_emit_run(
    handle: *mut c_void,
    ncubes: c_int,
    budget: *mut CPreaggBudget,
    cells_bufs: *mut SiftPartBuf,
    dist_buf: *mut SiftPartBuf,
    first_ncells_out: *mut u32,
    cube_flags_out: *mut u8,
    cube_elems_out: *mut u64,
    reset_after: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let nc = ncubes.max(0) as usize;
        // SAFETY: `handle`, `budget`, and per-cube arrays cover `nc` entries.
        unsafe {
            let st = &mut *handle.cast::<StreamFoldState>();
            let bud = &mut *budget;
            let mut cells_per_cube: Vec<Vec<u8>> = (0..nc).map(|_| Vec::new()).collect();
            let mut dist_bytes = Vec::new();
            let mut ncells = vec![0u32; nc];
            let mut cflags = vec![0u8; nc];
            let mut unfolded = bud.unfolded;
            st.emit_run(
                &mut unfolded,
                bud.slack,
                &mut cells_per_cube,
                &mut dist_bytes,
                &mut ncells,
                &mut cflags,
            );
            bud.unfolded = unfolded;
            let bufs = opt_slice_mut(cells_bufs, nc);
            let f_out = opt_slice_mut(first_ncells_out, nc);
            let cf_out = opt_slice_mut(cube_flags_out, nc);
            let ce_out = opt_slice_mut(cube_elems_out, nc);
            for k in 0..nc {
                if !cells_per_cube[k].is_empty() {
                    let _ = part_buf_append(&mut bufs[k], &cells_per_cube[k]);
                }
                f_out[k] = ncells[k];
                cf_out[k] |= cflags[k];
                ce_out[k] = st.cube_elems[k];
            }
            if !dist_bytes.is_empty() {
                let _ = part_buf_append(&mut *dist_buf, &dist_bytes);
            }
            if reset_after {
                st.reset_run();
            }
        }
        Ok(())
    })
}

/// Allocates a new Rust `PreaggImageSet` handle backing `SiftPreaggImage`.
///
/// # Safety
/// `active_leaves` covers `nactive` ints; `out_handle` and `err` are valid.
pub unsafe extern "C" fn sift_rs_preagg_images_new(
    ncols: c_int,
    active_leaves: *const c_int,
    nactive: c_int,
    out_handle: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `active_leaves` holds `nactive` leaf indices.
        let leaves: Vec<usize> = unsafe {
            opt_slice(active_leaves, nactive.max(0) as usize)
                .iter()
                .filter_map(|&c| usize::try_from(c).ok())
                .collect()
        };
        let boxed = Box::into_raw(Box::new(PreaggImageSet::new(
            ncols.max(0) as usize,
            &leaves,
        )))
        .cast::<c_void>();
        // SAFETY: `out_handle` is writable.
        unsafe {
            *out_handle = boxed;
        }
        Ok(())
    })
}

/// Drops a `PreaggImageSet` handle.
///
/// # Safety
/// `handle` must be null or allocated by `sift_rs_preagg_images_new`.
pub unsafe extern "C" fn sift_rs_preagg_images_free(handle: *mut c_void) {
    if !handle.is_null() {
        // SAFETY: `handle` was created by `Box::into_raw` in `sift_rs_preagg_images_new`.
        unsafe {
            drop(Box::from_raw(handle.cast::<PreaggImageSet>()));
        }
    }
}

/// Interns one byte slice into leaf `leaf` of `PreaggImageSet`.
///
/// # Safety
/// `handle`, `bytes` (for `len`), `code_out`, `prov_n_out`, `ok_out`, `err` must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_preagg_image_intern(
    handle: *mut c_void,
    leaf: c_int,
    bytes: *const c_char,
    len: u32,
    code_out: *mut u32,
    prov_n_out: *mut u32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `handle` and `bytes[..len]` are valid.
        unsafe {
            let set = &mut *handle.cast::<PreaggImageSet>();
            let slice = if len == 0 || bytes.is_null() {
                &[][..]
            } else {
                opt_slice(bytes.cast::<u8>(), len as usize)
            };
            if let Ok(li) = usize::try_from(leaf)
                && let Some(code) = set.intern(li, slice)
            {
                *code_out = code;
                if !prov_n_out.is_null()
                    && let Some(Some(d)) = set.leaves.get(li)
                {
                    *prov_n_out = d.len();
                }
                *ok_out = true;
            } else {
                *ok_out = false;
            }
        }
        Ok(())
    })
}

/// Encodes row strings in `col` into dictionary codes via `handle` (interning) or `dict` (bsearch),
/// and refreshes `prov_out` pointers in host memory when `handle` is non-null.
///
/// # Safety
/// All non-null pointers must be valid per C caller contract.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_preagg_image_codes(
    handle: *mut c_void,
    leaf: c_int,
    col: *const SiftColIn,
    nrows: c_int,
    selected: *const bool,
    strip_header: bool,
    dict: *const SiftDictEnc,
    codes_out: *mut u32,
    prov_out: *mut SiftDictEnc,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let nr = nrows.max(0) as usize;
        // SAFETY: `col` arrays and `codes_out` cover `nr` elements; `selected`/`dict`/`handle` are optional.
        unsafe {
            let c = &*col;
            let sel = (!selected.is_null()).then(|| opt_slice(selected, nr));
            let tags = (!c.tag.is_null()).then(|| opt_slice(c.tag, nr));
            let nulls = (!c.isnull.is_null()).then(|| opt_slice(c.isnull, nr));
            let ps = if c.s.is_null() {
                &[][..]
            } else {
                opt_slice(c.s, nr)
            };
            let ls = if c.slen.is_null() {
                &[][..]
            } else {
                opt_slice(c.slen, nr)
            };
            let codes = opt_slice_mut(codes_out, nr);

            let mut encode_rows = |lookup: &mut dyn FnMut(&[u8]) -> Option<u32>| -> bool {
                for r in 0..nr {
                    if sel.is_some_and(|s| !s[r])
                        || tags.is_some_and(|t| t[r] != 0)
                        || nulls.is_some_and(|n| n[r])
                    {
                        continue;
                    }
                    let raw = if ls[r] == 0 || ps[r].is_null() {
                        &[][..]
                    } else {
                        opt_slice(ps[r].cast::<u8>(), ls[r] as usize)
                    };
                    let val = strip_pg_varlena(raw, strip_header);
                    let Some(code) = lookup(val) else {
                        return false;
                    };
                    codes[r] = code;
                }
                true
            };

            if !handle.is_null() {
                let set = &mut *handle.cast::<PreaggImageSet>();
                let Ok(li) = usize::try_from(leaf) else {
                    *ok_out = false;
                    return Ok(());
                };
                if !encode_rows(&mut |val| set.intern(li, val)) {
                    *ok_out = false;
                    return Ok(());
                }
                if !prov_out.is_null()
                    && let Some(Some(d)) = set.leaves.get(li)
                {
                    let n = d.len() as usize;
                    let prov = &mut *prov_out;
                    prov.n = n as u32;
                    if n > 0 {
                        let p_arr = host_alloc_bytes(n * size_of::<*const c_char>(), false)
                            .cast::<*const c_char>();
                        let l_arr = host_alloc_bytes(n * size_of::<u32>(), false).cast::<u32>();
                        let b_arr = host_alloc_bytes(d.bytes.len().max(1), false);
                        if !d.bytes.is_empty() {
                            ptr::copy_nonoverlapping(d.bytes.as_ptr(), b_arr, d.bytes.len());
                        }
                        let p_sl = opt_slice_mut(p_arr, n);
                        let l_sl = opt_slice_mut(l_arr, n);
                        for k in 0..n {
                            let s = d.offsets[k] as usize;
                            let e = d.offsets[k + 1] as usize;
                            p_sl[k] = b_arr.add(s).cast::<c_char>();
                            l_sl[k] = (e - s) as u32;
                        }
                        prov.p = p_arr;
                        prov.len = l_arr;
                    }
                }
            } else {
                let d_entries = borrow_dicts(&dict, 1);
                let Some(entries) = d_entries.first().and_then(|o| o.as_deref()) else {
                    *ok_out = false;
                    return Ok(());
                };
                if !encode_rows(&mut |val| dict_find_sorted(entries, val)) {
                    *ok_out = false;
                    return Ok(());
                }
            }
            *ok_out = true;
        }
        Ok(())
    })
}

/// Finishes leaf `leaf` of `PreaggImageSet`, allocating a sorted `SiftDictEnc` in the active
/// host MemoryContext (including `row_codes` remapping provisional codes -> sorted codes).
///
/// # Safety
/// `handle`, `dict_out`, `ok_out`, and `err` must be valid.
pub unsafe extern "C" fn sift_rs_preagg_image_finish_leaf(
    handle: *mut c_void,
    leaf: c_int,
    dict_out: *mut *const SiftDictEnc,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `handle`, `dict_out`, and `ok_out` are valid.
        unsafe {
            let set = &*handle.cast::<PreaggImageSet>();
            let Some(Some(d)) = usize::try_from(leaf).ok().and_then(|i| set.leaves.get(i)) else {
                *dict_out = ptr::null();
                *ok_out = true;
                return Ok(());
            };
            let n = d.len() as usize;
            if n == 0 {
                *dict_out = ptr::null();
                *ok_out = true;
                return Ok(());
            }
            let (sorted_bytes, sorted_off, remap) = d.into_sorted();
            let enc = host_alloc_bytes(size_of::<SiftDictEnc>(), true).cast::<SiftDictEnc>();
            let p_arr =
                host_alloc_bytes(n * size_of::<*const c_char>(), false).cast::<*const c_char>();
            let l_arr = host_alloc_bytes(n * size_of::<u32>(), false).cast::<u32>();
            let rc_arr = host_alloc_bytes(n * size_of::<u32>(), false).cast::<u32>();
            let b_arr = host_alloc_bytes(sorted_bytes.len().max(1), false);
            if !sorted_bytes.is_empty() {
                ptr::copy_nonoverlapping(sorted_bytes.as_ptr(), b_arr, sorted_bytes.len());
            }
            ptr::copy_nonoverlapping(remap.as_ptr(), rc_arr, n);
            let p_sl = opt_slice_mut(p_arr, n);
            let l_sl = opt_slice_mut(l_arr, n);
            for k in 0..n {
                let s = sorted_off[k] as usize;
                let e = sorted_off[k + 1] as usize;
                p_sl[k] = b_arr.add(s).cast::<c_char>();
                l_sl[k] = (e - s) as u32;
            }
            *enc = SiftDictEnc {
                n: n as u32,
                p: p_arr,
                len: l_arr,
                row_codes: rc_arr,
                nrows: n as c_int,
            };
            *dict_out = enc.cast_const();
            *ok_out = true;
        }
        Ok(())
    })
}
