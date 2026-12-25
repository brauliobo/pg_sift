//! `ffi_guard!`-protected C-ABI exports backing:
//! - `src/col/f2/preagg/spec.c` (`grouping_sets` parser, per-fact rollups, cube builder)
//! - `src/col/f2/preagg/cost_synopsis.c` (`synopsis_may_carry_forward`)
//! - `src/col/f2/preagg/merge_lookup.c` (`build_concat_lineage_gmap`)
//! - `src/col/f2/preagg/build_read.c` (`compute_rem_want`)

use core::ffi::{CStr, c_char, c_int};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_preagg::spec_parse::{
    build_concat_lineage_gmap, build_dict_remap, build_grouping_set_cubes, build_per_fact_rollups,
    compute_rem_want, find_missing_corr_dict_strings, parse_grouping_sets,
    synopsis_may_carry_forward,
};
use sift_f2_preagg::wire::{PreaggCubeDesc, SIFT_PREAGG_MAX_CUBES, SIFT_PREAGG_MAX_DIMS};

use crate::f2_derived_compact_ffi::host_alloc_bytes;
use crate::f2_derived_compact_ffi::preagg_types::SiftPreaggCubeDesc;
use crate::ffi_guard;
use crate::guard::{opt_slice, opt_slice_mut};

use super::preagg_corr_ffi::SiftTransformCorrectionC;
use super::preagg_distinct::SiftDictEnc;
use super::preagg_fold_ffi::c_cube_to_rust;
use super::preagg_ops::SiftCompactLineageGranC;

fn rust_cube_to_c(r: &PreaggCubeDesc) -> SiftPreaggCubeDesc {
    SiftPreaggCubeDesc {
        ndims: r.ndims,
        nmeasures: r.nmeasures,
        ndistinct: r.ndistinct,
        nsketches: r.nsketches,
        flags: r.flags,
        bin_meas: r.bin_meas,
        enum_leaf: r.enum_leaf,
        max_groups_per_gran: r.max_groups_per_gran,
        bin_cut: r.bin_cut,
        dim_leaf: r.dim_leaf,
        dim_kind: r.dim_kind,
        meas_leaf: r.meas_leaf,
        meas_kind: r.meas_kind,
        dist_leaf: r.dist_leaf,
        gran_dir_off: r.gran_dir_off,
        cells_off: r.cells_off,
    }
}

unsafe fn alloc_c_str(s: &str) -> *const c_char {
    // SAFETY: active PG MemoryContext.
    unsafe {
        let p = host_alloc_bytes(s.len() + 1, false);
        if !s.is_empty() {
            ptr::copy_nonoverlapping(s.as_ptr(), p, s.len());
        }
        *p.add(s.len()) = 0;
        p.cast::<c_char>()
    }
}

/// Parses `grouping_sets` option string into flat C arrays allocated in host MemoryContext.
/// Sets `*why_out = NULL` on success or host-allocated error detail string on failure.
///
/// # Safety
/// `value` must be a valid NUL-terminated C string; output arrays cover `SIFT_PREAGG_MAX_CUBES`
/// and `SIFT_PREAGG_MAX_CUBES * SIFT_PREAGG_MAX_DIMS`.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_preagg_parse_grouping_sets(
    value: *const c_char,
    out_dims: *mut *const c_char,
    out_ndims: *mut c_int,
    out_nsets: *mut c_int,
    why_out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `value` is a valid C string.
        let s = unsafe { CStr::from_ptr(value) }.to_str().unwrap_or("");
        match parse_grouping_sets(s) {
            Ok(sets) => {
                // SAFETY: active PG MemoryContext; output buffers are sized for MAX_CUBES/MAX_DIMS.
                unsafe {
                    if !out_dims.is_null() && !out_ndims.is_null() {
                        let nd_sl = opt_slice_mut(out_ndims, SIFT_PREAGG_MAX_CUBES);
                        let d_sl =
                            opt_slice_mut(out_dims, SIFT_PREAGG_MAX_CUBES * SIFT_PREAGG_MAX_DIMS);
                        for (k, dims) in sets.iter().enumerate() {
                            nd_sl[k] = dims.len() as c_int;
                            for (j, name) in dims.iter().enumerate() {
                                d_sl[k * SIFT_PREAGG_MAX_DIMS + j] = alloc_c_str(name);
                            }
                        }
                    }
                    if !out_nsets.is_null() {
                        *out_nsets = sets.len() as c_int;
                    }
                    *why_out = ptr::null();
                }
            }
            Err(why) => {
                // SAFETY: active PG MemoryContext; `why_out` is writable.
                unsafe {
                    if !out_nsets.is_null() {
                        *out_nsets = 0;
                    }
                    *why_out = alloc_c_str(&why);
                }
            }
        }
        Ok(())
    })
}

/// Generates per-fact rollup cubes (`per_fact_rollups` in `spec.c`).
///
/// # Safety
/// `cubes` covers `SIFT_PREAGG_MAX_CUBES`; `elem_dims` covers `nelem` ints.
pub unsafe extern "C" fn sift_rs_preagg_per_fact_rollups(
    cubes: *mut SiftPreaggCubeDesc,
    ncubes: *mut c_int,
    elem_dims: *const c_int,
    nelem: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `cubes` covers MAX_CUBES; `elem_dims` covers `nelem`.
        unsafe {
            let cur_n = (*ncubes).max(1) as usize;
            let full = c_cube_to_rust(&*cubes);
            let edims: Vec<u16> = opt_slice(elem_dims, nelem.max(0) as usize)
                .iter()
                .map(|&x| x as u16)
                .collect();
            let added = build_per_fact_rollups(&full, &edims, cur_n);
            let dst = opt_slice_mut(cubes, SIFT_PREAGG_MAX_CUBES);
            for (i, c) in added.iter().enumerate() {
                dst[cur_n + i] = rust_cube_to_c(c);
            }
            *ncubes = (cur_n + added.len()) as c_int;
        }
        Ok(())
    })
}

/// Builds grouping-set cubes from resolved base-dim indices (`apply_grouping_sets` in `spec.c`).
///
/// # Safety
/// Input arrays cover `nsets`, `nsets * SIFT_PREAGG_MAX_DIMS`, `ndist`; `out_cubes` covers `nsets`.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_preagg_build_grouping_set_cubes(
    tmpl: *const SiftPreaggCubeDesc,
    nbase_dims: c_int,
    set_ndims: *const c_int,
    set_base_idx: *const c_int,
    nsets: c_int,
    dist_leaves: *const u16,
    dist_kinds: *const u8,
    ndist: c_int,
    out_cubes: *mut SiftPreaggCubeDesc,
    why_out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: inputs cover `nsets` and `ndist` entries.
        let (tmpl_r, sets_v, dist_v) = unsafe {
            let ns = nsets.max(0) as usize;
            let nd_arr = opt_slice(set_ndims, ns);
            let idx_arr = opt_slice(set_base_idx, ns * SIFT_PREAGG_MAX_DIMS);
            let mut sv = Vec::with_capacity(ns);
            for k in 0..ns {
                let len = nd_arr[k].max(0) as usize;
                let mut v = Vec::with_capacity(len);
                for j in 0..len {
                    v.push(idx_arr[k * SIFT_PREAGG_MAX_DIMS + j] as usize);
                }
                sv.push(v);
            }
            let nd = ndist.max(0) as usize;
            let dv: Vec<(u16, u8)> = if nd > 0 {
                opt_slice(dist_leaves, nd)
                    .iter()
                    .copied()
                    .zip(opt_slice(dist_kinds, nd).iter().copied())
                    .collect()
            } else {
                Vec::new()
            };
            (c_cube_to_rust(&*tmpl), sv, dv)
        };
        match build_grouping_set_cubes(&tmpl_r, nbase_dims.max(0) as usize, &sets_v, &dist_v) {
            Ok(cubes) => {
                // SAFETY: `out_cubes` covers `cubes.len()`; `why_out` is writable.
                unsafe {
                    let dst = opt_slice_mut(out_cubes, cubes.len());
                    for (d, c) in dst.iter_mut().zip(cubes.iter()) {
                        *d = rust_cube_to_c(c);
                    }
                    *why_out = ptr::null();
                }
            }
            Err(why) => {
                // SAFETY: active PG MemoryContext; `why_out` is writable.
                unsafe {
                    *why_out = alloc_c_str(why);
                }
            }
        }
        Ok(())
    })
}

/// Evaluates `synopsis_may_carry_forward` (`cost_synopsis.c`).
///
/// # Safety
/// `out_ok` and `err` must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_preagg_synopsis_may_carry(
    ledger_n: c_int,
    has_cur: bool,
    cur_base_relnum: u32,
    led_base_relnum: u32,
    cur_spec_hash: u32,
    led_spec_hash: u32,
    prev_bytes: u64,
    cur_bytes: u64,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `out_ok` is writable.
        unsafe {
            *out_ok = synopsis_may_carry_forward(
                ledger_n,
                has_cur,
                cur_base_relnum,
                led_base_relnum,
                cur_spec_hash,
                led_spec_hash,
                prev_bytes,
                cur_bytes,
            );
        }
        Ok(())
    })
}

/// Builds a `SIFT_CLNG_GRANULE_CONCAT` granule map (`sift_merge_lineage_gmap`).
///
/// # Safety
/// `src_ngranules[..ns]` and `out_gmap[..ng]` must be valid.
pub unsafe extern "C" fn sift_rs_preagg_build_concat_gmap(
    src_ngranules: *const u32,
    ns: u32,
    ng: u32,
    out_gmap: *mut SiftCompactLineageGranC,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `src_ngranules` covers `ns` elements.
        let sng = unsafe { opt_slice(src_ngranules, ns as usize) };
        let res = build_concat_lineage_gmap(sng, ng);
        // SAFETY: `out_gmap` covers `ng` elements; `out_ok` is writable.
        unsafe {
            if let Some(entries) = res {
                let dst = opt_slice_mut(out_gmap, entries.len());
                for (d, &(si, sg, fl)) in dst.iter_mut().zip(entries.iter()) {
                    *d = SiftCompactLineageGranC {
                        src_idx: si,
                        src_granule: sg,
                        flags: fl,
                        reserved: 0,
                    };
                }
                *out_ok = true;
            } else {
                *out_ok = false;
            }
        }
        Ok(())
    })
}

/// Computes remaining non-predicate wanted columns (`build_read.c`).
///
/// # Safety
/// All non-null arrays cover `ncols` items.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_preagg_compute_rem_want(
    want: *const bool,
    pred_want: *const bool,
    pass: *const bool,
    parent: *const i16,
    ncols: c_int,
    rem_out: *mut bool,
    any_rem_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let nc = ncols.max(0) as usize;
        // SAFETY: input/output arrays cover `nc` items.
        unsafe {
            let w = opt_slice(want, nc);
            let pw = opt_slice(pred_want, nc);
            let p_opt = (!pass.is_null()).then(|| opt_slice(pass, nc));
            let par_opt = (!parent.is_null()).then(|| opt_slice(parent, nc));
            let (rem, any) = compute_rem_want(w, pw, p_opt, par_opt);
            opt_slice_mut(rem_out, nc).copy_from_slice(&rem);
            *any_rem_out = any;
        }
        Ok(())
    })
}

pub type SiftCorrInternFn = unsafe extern "C" fn(
    *mut core::ffi::c_void,
    c_int,
    *const c_char,
    u32,
    *mut bool,
    *mut SiftErrBuf,
) -> SiftStatus;

unsafe fn borrow_one_dict<'a>(d: &SiftDictEnc) -> Vec<&'a [u8]> {
    let n = d.n as usize;
    if n == 0 || d.p.is_null() || d.len.is_null() {
        return Vec::new();
    }
    // SAFETY: `d.p` and `d.len` cover `n` entries.
    let (ps, ls) = unsafe {
        (
            opt_slice(d.p.cast_const(), n),
            opt_slice(d.len.cast_const(), n),
        )
    };
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let l = ls[i] as usize;
        let b = if l == 0 || ps[i].is_null() {
            &[][..]
        } else {
            // SAFETY: `ps[i]` covers `l` readable bytes.
            unsafe { opt_slice(ps[i].cast::<u8>(), l) }
        };
        out.push(b);
    }
    out
}

/// Scans `corrs` for strings missing from `dicts[leaf]` (when `is_dict_leaf[leaf]`) and calls
/// `intern_cb` for each missing string (`extend_dicts_with_corrs` in `merge_index.c`).
///
/// # Safety
/// All non-null pointers and callback must be valid per C caller contract.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_preagg_scan_corr_missing_dicts(
    corrs: *const SiftTransformCorrectionC,
    ncorrs: u32,
    payload: *const u8,
    payload_bytes: u32,
    dicts: *const *const SiftDictEnc,
    is_dict_leaf: *const bool,
    ncols: c_int,
    intern_cb: SiftCorrInternFn,
    cb_ctx: *mut core::ffi::c_void,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let nc = ncols.max(0) as usize;
        // SAFETY: input arrays cover `ncorrs`, `payload_bytes`, and `nc`.
        let (corr_spans, pay_sl, dict_vecs) = unsafe {
            let cs: Vec<(u32, u32)> = opt_slice(corrs, ncorrs as usize)
                .iter()
                .map(|c| (c.payload_off, c.payload_len))
                .collect();
            let ps = if payload.is_null() || payload_bytes == 0 {
                &[][..]
            } else {
                opt_slice(payload, payload_bytes as usize)
            };
            let dptrs = opt_slice(dicts, nc);
            let dl = opt_slice(is_dict_leaf, nc);
            let mut dv = Vec::with_capacity(nc);
            for i in 0..nc {
                if dl[i] && !dptrs[i].is_null() {
                    dv.push(Some(borrow_one_dict(&*dptrs[i])));
                } else {
                    dv.push(None);
                }
            }
            (cs, ps, dv)
        };
        let dict_refs: Vec<Option<&[&[u8]]>> = dict_vecs.iter().map(|o| o.as_deref()).collect();
        let missing = find_missing_corr_dict_strings(&corr_spans, pay_sl, &dict_refs);
        let mut all_ok = true;
        for (leaf, s) in missing {
            let mut ok = false;
            let mut eb = SiftErrBuf::zeroed();
            // SAFETY: `intern_cb` wraps PG image interning in `SIFT_HOST_TRY`.
            let rc = unsafe {
                intern_cb(
                    cb_ctx,
                    leaf as c_int,
                    s.as_ptr().cast::<c_char>(),
                    s.len() as u32,
                    &mut ok,
                    &mut eb,
                )
            };
            if rc != SiftStatus::Ok || !ok {
                all_ok = false;
                break;
            }
        }
        // SAFETY: `out_ok` is writable.
        unsafe {
            *out_ok = all_ok;
        }
        Ok(())
    })
}

/// Builds `old_d -> new_d` dictionary code remap (`extend_dicts_with_corrs` tail in `merge_index.c`).
///
/// # Safety
/// `old_d`, `new_d`, `remap_out[..old_d.n]`, `out_ok`, `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_preagg_build_dict_remap(
    old_d: *const SiftDictEnc,
    new_d: *const SiftDictEnc,
    remap_out: *mut u32,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `old_d` and `new_d` are valid.
        let (ov, nv) = unsafe { (borrow_one_dict(&*old_d), borrow_one_dict(&*new_d)) };
        let res = build_dict_remap(&ov, &nv);
        // SAFETY: `remap_out` covers `ov.len()` u32s; `out_ok` is writable.
        unsafe {
            if let Some(rm) = res {
                if !rm.is_empty() {
                    opt_slice_mut(remap_out, rm.len()).copy_from_slice(&rm);
                }
                *out_ok = true;
            } else {
                *out_ok = false;
            }
        }
        Ok(())
    })
}
